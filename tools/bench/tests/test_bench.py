"""Tests for tools/bench: python3 -m unittest discover -s tools/bench/tests"""

import csv
import io
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BENCH = HERE.parent
FIXTURES = HERE / "fixtures"
sys.path.insert(0, str(BENCH))

import bench  # noqa: E402


def fixture(name: str) -> str:
    return (FIXTURES / name).read_text(encoding="utf-8")


class MtrTest(unittest.TestCase):
    def test_the_last_hop_and_the_as_path(self) -> None:
        row = bench.parse_mtr(fixture("mtr-0.95.json"))
        self.assertEqual(row["loss_pct"], "2.5")
        self.assertEqual(row["avg_ms"], "53.0")
        self.assertEqual(row["best_ms"], "51.7")
        self.assertEqual(row["worst_ms"], "88.1")
        self.assertEqual(row["stdev_ms"], "4.6")
        self.assertEqual(row["sent"], "100")
        self.assertEqual(row["hops"], "5")
        # Unknown ASes are left out, repeats collapse.
        self.assertEqual(row["as_path"], "AS4134 AS2516")
        self.assertEqual(row["error"], "")

    def test_older_mtr_writes_numbers_as_strings(self) -> None:
        text = '{"report": {"mtr": {}, "hubs": [{"count": "1", "host": "x", "Loss%": "0.0", "Snt": "10", "Avg": "1.5"}]}}'
        row = bench.parse_mtr(text)
        self.assertEqual((row["loss_pct"], row["avg_ms"], row["sent"], row["as_path"]), ("0.0", "1.5", "10", ""))

    def test_garbage_and_empty_reports(self) -> None:
        with self.assertRaises(bench.BenchError):
            bench.parse_mtr("mtr: unable to get raw sockets")
        self.assertEqual(bench.parse_mtr('{"report": {"mtr": {}, "hubs": []}}'), {"error": "no hops"})


class IperfTest(unittest.TestCase):
    # Real iperf3 3.18 output (loopback, host details replaced).
    def test_tcp_single_stream(self) -> None:
        row = bench.parse_iperf(fixture("iperf-tcp1.json"))
        self.assertEqual(row["direction"], "src_to_dst")
        self.assertEqual(row["streams"], "1")
        self.assertEqual(row["mbps"], "68370.82")  # what the receiver got
        self.assertEqual(row["retransmits"], "15")
        self.assertEqual(row["congestion"], "cubic")
        self.assertEqual(row["error"], "")

    def test_tcp_reverse_parallel(self) -> None:
        row = bench.parse_iperf(fixture("iperf-tcp2-reverse.json"))
        self.assertEqual((row["direction"], row["streams"]), ("dst_to_src", "2"))
        self.assertEqual(row["mbps"], "120469.29")

    def test_udp_both_ways(self) -> None:
        row = bench.parse_iperf(fixture("iperf-udp.json"))
        self.assertEqual((row["direction"], row["mbps"], row["loss_pct"]), ("src_to_dst", "49.85", "0.00"))
        self.assertEqual(row["jitter_ms"], "0.024")
        self.assertEqual(row["retransmits"], "")
        row = bench.parse_iperf(fixture("iperf-udp-reverse.json"))
        self.assertEqual((row["direction"], row["mbps"]), ("dst_to_src", "50.04"))

    def test_failures_become_rows_with_the_reason(self) -> None:
        busy = bench.parse_iperf(fixture("iperf-busy.json"))
        self.assertEqual(busy["mbps"], "")
        self.assertIn("server is busy", busy["error"])
        refused = bench.parse_iperf(fixture("iperf-refused.json"))
        self.assertIn("Connection refused", refused["error"])
        with self.assertRaises(bench.BenchError):
            bench.parse_iperf("iperf3: error - unable to connect")


class CliTest(unittest.TestCase):
    def run_bench(self, *args: str) -> str:
        done = subprocess.run(
            [sys.executable, "-I", str(BENCH / "bench.py"), *args], capture_output=True, text=True, check=True
        )
        return done.stdout

    def test_rows_match_the_headers_and_quote_commas(self) -> None:
        line = self.run_bench(
            "iperf", str(FIXTURES / "iperf-refused.json"), "--test", "tcp1", "--src", "jp", "--dst", "uk",
            "--run-id", "jp-1", "--ts", "2026-11-29T12:30:00Z", "--slot", "20:30",
        )
        header = self.run_bench("header", "iperf")
        rows = list(csv.DictReader(io.StringIO(header + line)))
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["slot_bjt"], "20:30")
        self.assertIn("firewall issue, etc.", rows[0]["error"])  # commas survive

    def test_a_missing_output_file_is_a_row_not_a_crash(self) -> None:
        line = self.run_bench("mtr", "/nonexistent/mtr.json", "--proto", "icmp", "--src", "a", "--dst", "b")
        self.assertTrue(line.rstrip().endswith(",no output"), line)

    def test_beijing_time(self) -> None:
        import datetime as dt

        ts, slot = bench.now(dt.datetime(2026, 11, 29, 12, 30, 5, 123, tzinfo=dt.timezone.utc))
        self.assertEqual((ts, slot), ("2026-11-29T12:30:05Z", "20:30"))

    def test_config_for_a_throwaway_data_directory(self) -> None:
        text = bench.lightning_config('/tmp/a "b"', "https://relay.example.com")
        self.assertEqual(
            text,
            'download_dir = "/tmp/a \\"b\\""\n\n[network]\nlan_discovery = false\n'
            'custom_relay_url = "https://relay.example.com"\n',
        )
        self.assertNotIn("custom_relay_url", bench.lightning_config("/tmp/x"))
        with self.assertRaises(bench.BenchError):
            bench.lightning_config("/tmp/x", "relay.example.com:443")
        try:
            import tomllib
        except ImportError:  # Python < 3.11
            return
        parsed = tomllib.loads(text)
        self.assertEqual(parsed["network"], {"lan_discovery": False, "custom_relay_url": "https://relay.example.com"})


class SummaryTest(unittest.TestCase):
    def write(self, directory: Path, kind: str, rows: list[dict[str, str]]) -> None:
        fields = bench.HEADERS[kind]
        with (directory / f"{kind}.csv").open("w", newline="", encoding="utf-8") as handle:
            writer = csv.DictWriter(handle, fieldnames=fields)
            writer.writeheader()
            for row in rows:
                writer.writerow({name: row.get(name, "") for name in fields})

    def test_flags_follow_section_11(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "cn").mkdir()
            (root / "jp").mkdir()
            peak = {"src": "cn", "dst": "uk", "slot_bjt": "21:30"}
            self.write(root / "cn", "mtr", [
                {**peak, "run_id": "r1", "proto": "icmp", "loss_pct": "3.0", "avg_ms": "250", "as_path": "AS4134 AS2856"},
                {**peak, "run_id": "r2", "proto": "icmp", "loss_pct": "1.0", "avg_ms": "260", "as_path": "AS4134 AS2856"},
                {**peak, "run_id": "r3", "proto": "icmp", "loss_pct": "4.0", "avg_ms": "255", "as_path": "AS4809 AS2856"},
            ])
            self.write(root / "cn", "iperf", [
                {**peak, "run_id": "r1", "test": "tcp1", "mbps": "12"},
                {**peak, "run_id": "r1", "test": "tcp4", "mbps": "40"},
                {**peak, "run_id": "r1", "test": "udp50", "loss_pct": "12.5"},
                {**peak, "run_id": "r2", "test": "tcp1", "mbps": "", "error": "server is busy"},
            ])
            self.write(root / "cn", "transfer", [
                {**peak, "route": "direct", "mbps": "4", "sha256_ok": "true", "exit_code": "0"},
                {**peak, "route": "direct", "mbps": "", "sha256_ok": "false", "exit_code": "1"},
            ])
            calm = {"src": "jp", "dst": "uk", "slot_bjt": "10:00"}
            self.write(root / "jp", "mtr", [{**calm, "run_id": "j1", "proto": "icmp", "loss_pct": "0.0", "avg_ms": "220"}])
            self.write(root / "jp", "iperf", [
                {**calm, "run_id": "j1", "test": "tcp1", "mbps": "300"},
                {**calm, "run_id": "j1", "test": "tcp4", "mbps": "320"},
            ])

            rows = {(r["src"], r["dst"], r["slot_bjt"]): r for r in bench.summarize(root)}
            cn = rows[("cn", "uk", "21:30")]
            self.assertEqual(cn["runs"], "3")
            self.assertEqual(cn["icmp_loss_pct_p50"], "3.0")
            self.assertEqual(cn["tcp1_mbps_p50"], "12.00")  # the failed run is not a zero
            self.assertEqual(cn["quic_mbps_p50"], "4.00")  # failed transfers are not counted
            self.assertEqual(cn["as_paths"], "AS4134 AS2856 | AS4809 AS2856")
            self.assertEqual(set(cn["flags"].split()), {"bad_at_peak", "parallel_helps", "udp_qos_suspected", "quic_below_tcp"})
            jp = rows[("jp", "uk", "10:00")]
            self.assertEqual(jp["flags"], "")

    def test_times_are_filed_under_the_planned_slot(self) -> None:
        self.assertEqual(bench.planned_slot("20:30"), "20:30")
        self.assertEqual(bench.planned_slot("20:31"), "20:30")
        self.assertEqual(bench.planned_slot("21:29"), "20:30")
        self.assertEqual(bench.planned_slot("21:30"), "21:30")
        self.assertEqual(bench.planned_slot("02:59"), "02:00")
        self.assertEqual(bench.planned_slot("03:00"), "03:00")  # outside every slot: kept
        self.assertEqual(bench.planned_slot("09:59"), "09:59")
        self.assertEqual(bench.planned_slot(""), "")
        self.assertEqual(bench.planned_slot("25:00"), "25:00")

    def test_a_late_matrix_run_and_a_transfer_later_in_the_hour_meet_their_slot(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "jp").mkdir()
            (root / "uk").mkdir()
            pair = {"src": "jp", "dst": "uk"}
            # cron started this run a minute late; the transfer was timed at 20:52.
            self.write(root / "jp", "iperf", [{**pair, "slot_bjt": "20:31", "run_id": "j1", "test": "tcp1", "mbps": "100"}])
            self.write(root / "uk", "transfer", [
                {**pair, "slot_bjt": "20:52", "route": "direct", "mbps": "30", "sha256_ok": "true", "exit_code": "0"},
            ])
            rows = bench.summarize(root)
            self.assertEqual([(r["src"], r["dst"], r["slot_bjt"]) for r in rows], [("jp", "uk", "20:30")])
            self.assertEqual(rows[0]["tcp1_mbps_p50"], "100.00")
            self.assertEqual(rows[0]["quic_mbps_p50"], "30.00")
            self.assertIn("quic_below_tcp", rows[0]["flags"].split())


class PeersFileTest(unittest.TestCase):
    def read(self, text: str) -> subprocess.CompletedProcess:
        with tempfile.TemporaryDirectory() as tmp:
            peers = Path(tmp) / "peers.txt"
            peers.write_text(textwrap.dedent(text), encoding="utf-8")
            script = (
                f'source "{BENCH / "lib.sh"}"; read_peers "{peers}"; '
                'for i in "${!PEER_NAMES[@]}"; do echo "${PEER_NAMES[$i]} ${PEER_HOSTS[$i]} ${PEER_PORTS[$i]}"; done'
            )
            return subprocess.run(["bash", "-c", script], capture_output=True, text=True, check=False)

    def test_comments_ports_and_defaults(self) -> None:
        done = self.read("""\
            # name host [port]
            jp 192.0.2.1   # Tokyo
            sg relay-sg.example.com 5202

            uk 2001:db8::1
        """)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stdout.splitlines(), [
            "jp 192.0.2.1 5201", "sg relay-sg.example.com 5202", "uk 2001:db8::1 5201",
        ])

    def test_mistakes_are_refused(self) -> None:
        for text, message in (
            ("jp\n", "no host"),
            ("jp 192.0.2.1 port\n", "not a port"),
            ("jp 192.0.2.1 5201 extra\n", "unexpected text"),
            ("j/p 192.0.2.1\n", "not a valid name"),
            ("# nothing\n", "lists no nodes"),
        ):
            with self.subTest(text=text):
                done = self.read(text)
                self.assertNotEqual(done.returncode, 0)
                self.assertIn(message, done.stderr)


if __name__ == "__main__":
    unittest.main()
