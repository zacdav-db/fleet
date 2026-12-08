import inspect
import struct
import time
import unittest
from unittest.mock import patch

from psycopg_pool import ConnectionPool

from . import main


class LiveFeedTest(unittest.TestCase):
    def setUp(self):
        lake = patch.object(main, "lakebase")
        self.addCleanup(lake.stop)
        self.lake = lake.start()
        self.lake.available = True
        self.feed = main.LiveFeed()

    def test_poll_tracks_sim_lag_and_frame_header(self):
        now_ms = time.time() * 1000
        self.lake.fetch.return_value = (["c"] * 8, [(1, now_ms - 90_000, -33.0, 151.0, 50.0, 90.0, 60.0, "driving"),
                                                    (2, now_ms - 30_000, -33.1, 151.1, 0.0, 0.0, 20.0, "parked")])
        self.feed.poll()
        health = self.feed.health(time.time())
        self.assertEqual(health["vehicles"], 2)
        self.assertEqual(health["live_source"], "lakebase")
        self.assertAlmostEqual(health["sim_lag_s"], 30, delta=2)
        self.assertLess(health["last_poll_age_s"], 2)
        n, version, server_ms = struct.unpack_from("<II d", self.feed.frame)
        self.assertEqual((n, version), (2, 1))
        self.assertAlmostEqual(server_ms, now_ms, delta=5_000)

    def test_empty_poll_keeps_last_frame(self):
        self.lake.fetch.return_value = (["c"] * 8, [(1, 1.0, -33.0, 151.0, 0.0, 0.0, 50.0, "parked")])
        self.feed.poll()
        frame = self.feed.frame
        self.lake.fetch.return_value = ([], [])
        with patch.object(main.warehouse, "arrow") as arrow:
            arrow.return_value.to_pylist.return_value = []
            with self.assertRaises(RuntimeError):
                self.feed.poll()
            self.assertIn("INTERVAL 30 MINUTES", arrow.call_args.args[0])
        self.assertEqual(self.feed.frame, frame)


class EventFeedTest(unittest.TestCase):
    def test_tracks_latest_fuel_event_per_vehicle(self):
        feed = main.EventFeed()
        ev = lambda vid, ts, kind: {"vehicle_id": vid, "ts_ms": ts, "event_type": kind, "lat": 0, "lon": 0,
                                    "value": None, "detail": None, "fuel_station_name": "BP"}
        changed = feed._track_fuel([ev(1, 1000, "refuel_start"), ev(2, 1000, "speeding"), ev(3, 900, "refuel_start")])
        self.assertEqual({r["vehicle_id"] for r in changed}, {1, 3})
        changed = feed._track_fuel([ev(1, 1500, "refuel"), ev(3, 800, "refuel")])
        self.assertEqual([r["event_type"] for r in changed], ["refuel"])
        self.assertEqual(feed.fuel[1]["event_type"], "refuel")
        self.assertEqual(feed.fuel[3]["event_type"], "refuel_start")
        feed._track_fuel([ev(4, 1500 + main.FUEL_STATE_KEEP_MS, "refuel_start")])
        self.assertEqual(set(feed.fuel), {4})


class PoolOptionsTest(unittest.TestCase):
    def test_installed_pool_supports_health_checks(self):
        params = inspect.signature(ConnectionPool.__init__).parameters
        for name in ("check", "max_lifetime", "max_idle", "reconnect_timeout"):
            self.assertIn(name, params)
