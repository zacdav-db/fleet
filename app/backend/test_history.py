import json
import unittest
from datetime import date, datetime, timedelta, timezone
from unittest.mock import patch

import pyarrow as pa

from . import main


class HistoryRoutingTest(unittest.TestCase):
    def setUp(self):
        self.start = datetime(2026, 11, 3, tzinfo=timezone.utc)
        self.end = self.start + timedelta(days=30)
        self.coverage = (self.start, self.end, date(2026, 8, 5))
        cache = patch.object(main, "cache", main.TTLCache(ttl=0))
        self.addCleanup(cache.stop)
        cache.start()
        lake = patch.object(main, "lakebase")
        delta = patch.object(main, "warehouse")
        self.addCleanup(lake.stop)
        self.addCleanup(delta.stop)
        self.lake = lake.start()
        self.delta = delta.start()
        self.lake.available = True
        self.delta.arrow.return_value = pa.Table.from_pylist([{"source": "delta"}])

    def trips(self, start, end):
        return json.loads(main.vehicle_trips(7, int(start.timestamp() * 1000), int(end.timestamp() * 1000)).body)

    def test_hot_trips_keep_delta_replay_path(self):
        self.lake.fetch.side_effect = [([], [self.coverage]), (["trip_id"], [(8,), (9,)])]
        self.delta.arrow.return_value = pa.Table.from_pylist([
            {"trip_id": 8, "polyline": "abc", "point_ts_ms": [0, 1]},
        ])
        self.assertEqual(self.trips(self.start, self.end), [
            {"trip_id": 8, "polyline": "abc", "point_ts_ms": [0, 1]},
            {"trip_id": 9, "polyline": None, "point_ts_ms": None},
        ])
        self.assertIn(".trip_paths", self.delta.arrow.call_args.args[0])

    def test_partial_trip_window_uses_delta(self):
        self.lake.fetch.return_value = ([], [self.coverage])
        for start, end in ((self.start - timedelta(seconds=1), self.end),
                           (self.start, self.end + timedelta(seconds=1))):
            self.assertEqual(self.trips(start, end), [{"source": "delta"}])
        self.assertEqual(self.lake.fetch.call_count, 2)
        self.assertIn(".trips", self.delta.arrow.call_args.args[0])

    def test_empty_hot_trips_do_not_query_delta(self):
        self.lake.fetch.side_effect = [([], [self.coverage]), (["trip_id"], [])]
        self.assertEqual(self.trips(self.start, self.end), [])
        self.delta.arrow.assert_not_called()

    def test_coverage_error_falls_back_to_full_delta_trips(self):
        self.lake.fetch.side_effect = [([], [self.coverage]), RuntimeError("offline")]
        self.assertEqual(self.trips(self.start, self.end), [{"source": "delta"}])
        self.assertIn(".trips", self.delta.arrow.call_args.args[0])

    def test_daily_hot_from_inclusive_and_delta_for_older_or_full_request(self):
        cut = self.coverage[2]
        self.lake.fetch.side_effect = [([], [self.coverage]), (["local_date"], [(cut,)]),
                                       ([], [self.coverage]), ([], [self.coverage])]
        self.assertEqual(json.loads(main.vehicle_daily(7, cut).body), [{"local_date": cut.isoformat()}])
        self.assertEqual(json.loads(main.vehicle_daily(7, cut - timedelta(days=1)).body), [{"source": "delta"}])
        self.assertEqual(json.loads(main.vehicle_daily(7).body), [{"source": "delta"}])
        self.assertEqual(self.delta.arrow.call_count, 2)

    def test_full_daily_coverage_preserves_unbounded_api(self):
        self.lake.fetch.side_effect = [([], [(self.start, self.end, None)]), (["local_date"], [])]
        self.assertEqual(json.loads(main.vehicle_daily(7).body), [])
        self.delta.arrow.assert_not_called()
