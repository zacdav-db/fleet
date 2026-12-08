#!/usr/bin/env bash
# One-time workspace setup for Zerobus ingest (the bundle cannot create service principals or secret values).
#   scripts/bootstrap_ingest_sp.sh [profile] [scope]
# Creates (or reuses) the "fleet-live-ingest" service principal, mints an OAuth secret for it, stores
# FLEET_SP_CLIENT_ID / FLEET_SP_CLIENT_SECRET in the secret scope, and prints the application id to set as
# the bundle variable ingest_sp_application_id. Requires workspace admin.
set -euo pipefail
PROFILE="${1:?usage: scripts/bootstrap_ingest_sp.sh <cli-profile> [secret-scope]}"
SCOPE="${2:-fleet-live-ingest}"
NAME="fleet-live-ingest"
db() { databricks -p "$PROFILE" "$@"; }

SP_JSON=$(db service-principals list --filter "displayName eq \"$NAME\"" -o json)
SP_ID=$(python3 -c 'import json,sys;d=json.load(sys.stdin);print(d[0]["id"] if d else "")' <<<"$SP_JSON")
if [[ -z "$SP_ID" ]]; then
  SP_JSON=$(db service-principals create --display-name "$NAME" -o json)
  SP_ID=$(python3 -c 'import json,sys;print(json.load(sys.stdin)["id"])' <<<"$SP_JSON")
  SP_JSON="[$SP_JSON]"
  echo "created service principal $NAME ($SP_ID)"
fi
APP_ID=$(python3 -c 'import json,sys;print(json.load(sys.stdin)[0]["applicationId"])' <<<"$SP_JSON")

if ! db secrets list-scopes -o json | python3 -c "import json,sys;sys.exit(0 if any(s['name']=='$SCOPE' for s in json.load(sys.stdin)) else 1)"; then
  db secrets create-scope "$SCOPE"
  echo "created secret scope $SCOPE"
fi

if ! db secrets list-secrets "$SCOPE" -o json | python3 -c "import json,sys;sys.exit(0 if any(s['key']=='FLEET_SP_CLIENT_SECRET' for s in json.load(sys.stdin)) else 1)"; then
  SECRET=$(db service-principal-secrets-proxy create "$SP_ID" -o json | python3 -c 'import json,sys;print(json.load(sys.stdin)["secret"])')
  db secrets put-secret "$SCOPE" FLEET_SP_CLIENT_SECRET --string-value "$SECRET"
  unset SECRET
  echo "stored a new OAuth secret for $NAME in $SCOPE"
fi
db secrets put-secret "$SCOPE" FLEET_SP_CLIENT_ID --string-value "$APP_ID"
echo "ingest_sp_application_id=$APP_ID"
