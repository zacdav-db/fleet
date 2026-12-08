import os
import re
import threading
import time
from contextlib import contextmanager
from functools import cached_property

from databricks import sql as dbsql
from databricks.sdk import WorkspaceClient
from databricks.sdk.core import Config

_SCHEMA_RE = re.compile(r"^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$")


def _quote_schema(value: str) -> str:
    """`catalog`.`schema` so hyphenated catalog names (common in shared workspaces) are valid SQL."""
    if not value:
        return ""
    if not _SCHEMA_RE.match(value):
        raise RuntimeError(f"FLEET_SCHEMA must look like catalog.schema, got {value!r}")
    return ".".join(f"`{part}`" for part in value.split("."))


FLEET_SCHEMA = os.getenv("FLEET_SCHEMA", "")
CATALOG_SCHEMA = _quote_schema(FLEET_SCHEMA)
WAREHOUSE_ID = os.getenv("DATABRICKS_WAREHOUSE_ID", "")
LAKEBASE_INSTANCE = os.getenv("LAKEBASE_INSTANCE", "")
LAKEBASE_DB = os.getenv("LAKEBASE_DB", "databricks_postgres")
# Statement timeout for app reads; live polls run every 2 s, so anything slower is a stuck connection.
LAKEBASE_STATEMENT_TIMEOUT_MS = int(os.getenv("LAKEBASE_STATEMENT_TIMEOUT_MS", "5000"))


def config_errors() -> list[str]:
    errors = []
    if not FLEET_SCHEMA:
        errors.append("FLEET_SCHEMA (catalog.schema of the fleet Delta tables) is not set")
    if not WAREHOUSE_ID:
        errors.append("DATABRICKS_WAREHOUSE_ID is not set (map the app's sql-warehouse resource in app.yaml)")
    return errors


class _Workspace:
    """Lazily resolved SDK config so importing the backend (tests, tooling) needs no credentials."""

    @cached_property
    def cfg(self) -> Config:
        return Config()

    @cached_property
    def client(self) -> WorkspaceClient:
        return WorkspaceClient(config=self.cfg)


workspace = _Workspace()


class Warehouse:
    """Small pool of warehouse connections; Arrow results for compact transfer."""

    def __init__(self, size: int = 4):
        self._free: list = []
        self._lock = threading.Lock()
        self._size = size

    def _connect(self):
        if not WAREHOUSE_ID:
            raise RuntimeError("DATABRICKS_WAREHOUSE_ID is not set; cannot query Delta")
        cfg = workspace.cfg
        return dbsql.connect(
            server_hostname=cfg.host.replace("https://", ""),
            http_path=f"/sql/1.0/warehouses/{WAREHOUSE_ID}",
            credentials_provider=lambda: cfg.authenticate,
        )

    @contextmanager
    def cursor(self):
        with self._lock:
            conn = self._free.pop() if self._free else None
        if conn is None:
            conn = self._connect()
        try:
            with conn.cursor() as cur:
                yield cur
        except Exception:
            try:
                conn.close()
            except Exception:
                pass
            raise
        else:
            with self._lock:
                if len(self._free) < self._size:
                    self._free.append(conn)
                    conn = None
            if conn is not None:
                conn.close()

    def arrow(self, query: str, params: dict | None = None):
        with self.cursor() as cur:
            cur.execute(query, params or {})
            return cur.fetchall_arrow()


warehouse = Warehouse()


class Lakebase:
    """psycopg pool with OAuth tokens rotated before their 1 h expiry.

    Every connection has TCP keepalives, a TCP user timeout and a statement timeout, and the pool checks
    connections before handing them out, so a dropped or stalled connection fails fast instead of hanging
    the pollers. If Lakebase is unavailable at startup, `ensure_started` keeps retrying in the background.
    """

    RETRY_S = 60.0

    def __init__(self):
        self._pool = None
        self._token = None
        self._token_ts = 0.0
        self._token_lock = threading.Lock()
        self._start_lock = threading.Lock()
        self._last_attempt = 0.0
        self.available = False
        self.last_error: str | None = None

    def _password(self) -> str:
        with self._token_lock:
            if not self._token or time.time() - self._token_ts > 40 * 60:
                cred = workspace.client.database.generate_database_credential(
                    instance_names=[LAKEBASE_INSTANCE], request_id=str(time.time())
                )
                self._token, self._token_ts = cred.token, time.time()
            return self._token

    def _refresh_token(self):
        with self._token_lock:
            self._token = None

    def start(self):
        with self._start_lock:
            if self.available:
                return
            self._last_attempt = time.time()
            if not LAKEBASE_INSTANCE:
                self.last_error = "LAKEBASE_INSTANCE is not set; serving from Delta only"
                print(self.last_error)
                return
            try:
                import psycopg
                from psycopg_pool import ConnectionPool

                ws = workspace.client
                inst = ws.database.get_database_instance(LAKEBASE_INSTANCE)
                user = os.getenv("PGUSER") or ws.current_user.me().user_name or workspace.cfg.client_id
                host = inst.read_write_dns
                lb = self

                class TokenConn(psycopg.Connection):
                    @classmethod
                    def connect(cls, conninfo="", **kw):
                        kw["password"] = lb._password()
                        try:
                            return super().connect(conninfo, **kw)
                        except psycopg.OperationalError:
                            # An expired or revoked token fails at login; retry once with a fresh one.
                            lb._refresh_token()
                            kw["password"] = lb._password()
                            return super().connect(conninfo, **kw)

                pool = ConnectionPool(
                    conninfo=f"host={host} dbname={LAKEBASE_DB} user={user} sslmode=require",
                    connection_class=TokenConn,
                    kwargs={
                        "autocommit": True,
                        "connect_timeout": 10,
                        "keepalives": 1,
                        "keepalives_idle": 30,
                        "keepalives_interval": 10,
                        "keepalives_count": 3,
                        "tcp_user_timeout": 30_000,
                        "options": f"-c statement_timeout={LAKEBASE_STATEMENT_TIMEOUT_MS}",
                        "application_name": "fleet-live-app",
                    },
                    min_size=1,
                    max_size=8,
                    open=False,
                    timeout=10,
                    max_lifetime=30 * 60,
                    max_idle=5 * 60,
                    reconnect_timeout=60,
                    check=ConnectionPool.check_connection,
                )
                pool.open(wait=True, timeout=30)
                with pool.connection() as c:
                    c.execute("select 1")
                if self._pool is not None:
                    self._pool.close()
                self._pool = pool
                self.available = True
                self.last_error = None
                print(f"Lakebase connected: {host} as {user}")
            except Exception as e:  # app still serves from Delta
                self.last_error = f"{type(e).__name__}: {e}"
                print(f"Lakebase unavailable, falling back to Delta (retrying every {self.RETRY_S:.0f}s): {e}")
                self.available = False

    def ensure_started(self):
        """Retry a failed startup at most once a minute; cheap to call from every poll."""
        if not self.available and LAKEBASE_INSTANCE and time.time() - self._last_attempt >= self.RETRY_S:
            self.start()

    def fetch(self, query: str, params=None):
        if self._pool is None:
            raise RuntimeError("Lakebase pool is not started")
        with self._pool.connection() as c:
            cur = c.execute(query, params)
            cols = [d.name for d in cur.description]
            return cols, cur.fetchall()


lakebase = Lakebase()
