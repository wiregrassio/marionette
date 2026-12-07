#!/usr/bin/env python3
"""Measure a built Marionette: image size, cold start, session start, tool latency, Jitter.

    scripts/measure.py --image marionette:kit --core-image marionette:core \
        --jitter-config <filled jitter.toml> --label <docker label key=value>

Every flag is required. Needs Docker and Python 3.8+ on the host, nothing else. Prints a
Markdown report on stdout; docs/OPERATION.md records one run of it with its environment. Every
container and volume it creates carries --label and is removed before it exits.

Latencies are wall time seen from the host through `docker exec -i`, so they include Docker's
pipe relay. The in-container cost of a call is in each session's `tool_call` events.
"""

import argparse
import json
import statistics
import subprocess
import sys
import time
import uuid

CONFIG = {
    "MARIONETTE_TARGET": "attach",
    "MARIONETTE_GIT_IDENTITY": "Measure <measure@example.invalid>",
    "MARIONETTE_RUN_TIMEOUT_MAX_S": "60",
    "MARIONETTE_OUTPUT_MAX_BYTES": "65536",
    "MARIONETTE_CLONE_TIMEOUT_S": "60",
}


def sh(*args, check=True):
    done = subprocess.run(args, capture_output=True, text=True)
    if check and done.returncode != 0:
        sys.exit(f"command failed: {' '.join(args)}\n{done.stderr}")
    return done.stdout.strip()


class Container:
    """One labelled Marionette container on a fresh volume, removed on exit."""

    def __init__(self, image, label, jitter=None):
        self.name = f"marionette-measure-{uuid.uuid4().hex[:8]}"
        self.volume = f"{self.name}-target"
        self.image, self.label, self.jitter = image, label, jitter

    def __enter__(self):
        sh("docker", "volume", "create", "--label", self.label, self.volume)
        args = ["docker", "run", "--detach", "--name", self.name, "--label", self.label,
                "--read-only", "--tmpfs", "/run/marionette:exec,mode=1777",
                "--tmpfs", "/tmp:exec,mode=1777",
                "--mount", f"type=volume,src={self.volume},dst=/target"]
        env = dict(CONFIG, MARIONETTE_JITTER="off")
        if self.jitter:
            args += ["--mount", f"type=bind,src={self.jitter},dst=/etc/jitter.toml,readonly"]
            env["MARIONETTE_JITTER"] = "/etc/jitter.toml"
        for key, value in env.items():
            args += ["--env", f"{key}={value}"]
        self.run_started = time.perf_counter()
        sh(*args, self.image)
        return self

    def __exit__(self, *exc):
        sh("docker", "rm", "--force", self.name, check=False)
        sh("docker", "volume", "rm", self.volume, check=False)

    def wait_ready(self):
        """Seconds from `docker run` to the first answered `initialize`, seen from the host."""
        deadline = time.time() + 30
        while time.time() < deadline:
            session = Session(self.name)
            try:
                if session.initialize():
                    return time.perf_counter() - self.run_started
            finally:
                session.close()
            time.sleep(0.02)
        sys.exit(f"{self.name} never became ready:\n" + sh("docker", "logs", self.name))

    def init_startup_ms(self):
        """Milliseconds from the first log line's timestamp base (container start) to `ready`,
        both read from Docker's own timestamps on the container log."""
        started = sh("docker", "inspect", "--format", "{{.State.StartedAt}}", self.name)
        logs = subprocess.run(["docker", "logs", "--timestamps", self.name],
                              capture_output=True, text=True)
        for line in (logs.stdout + logs.stderr).splitlines():
            if "event=ready" in line:
                return (parse_time(line.split(" ", 1)[0]) - parse_time(started)) * 1000
        sys.exit("no ready event in the container log")


def parse_time(stamp):
    """RFC 3339 with nanoseconds to float seconds."""
    date, _, rest = stamp.rstrip("Z").partition("T")
    whole, _, frac = rest.partition(".")
    base = time.mktime(time.strptime(f"{date}T{whole}", "%Y-%m-%dT%H:%M:%S"))
    return base + float("0." + (frac or "0"))


class Session:
    """One MCP session over `docker exec -i`."""

    def __init__(self, container):
        self.proc = subprocess.Popen(
            ["docker", "exec", "-i", container, "/bin/marionette", "mcp"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        self.next_id = 0

    def request(self, method, params):
        self.next_id += 1
        message = {"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params}
        try:
            self.proc.stdin.write(json.dumps(message) + "\n")
            self.proc.stdin.flush()
        except BrokenPipeError:
            return None
        line = self.proc.stdout.readline()
        return json.loads(line) if line else None

    def initialize(self):
        return self.request("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                           "clientInfo": {"name": "measure", "version": "0"}})

    def call(self, tool, arguments):
        answer = self.request("tools/call", {"name": tool, "arguments": arguments})
        if answer is None or "error" in answer or answer["result"].get("isError"):
            sys.exit(f"{tool} failed: {answer}")
        return answer["result"]

    def close(self):
        self.proc.stdin.close()
        self.proc.wait(timeout=10)


def spread(samples_ms):
    ordered = sorted(samples_ms)
    pick = lambda q: ordered[min(len(ordered) - 1, int(q * len(ordered)))]
    return f"{statistics.median(ordered):.2f} | {pick(0.95):.2f} | {ordered[-1]:.2f}"


def timed(fn, count):
    samples = []
    for _ in range(count):
        start = time.perf_counter()
        fn()
        samples.append((time.perf_counter() - start) * 1000)
    return samples


def main():
    ap = argparse.ArgumentParser()
    for flag in ("--image", "--core-image", "--jitter-config", "--label"):
        ap.add_argument(flag, required=True)
    args = ap.parse_args()

    print("## Sizes\n\n| Artifact | Bytes | MB |\n|---|---:|---:|")
    for image in (args.core_image, args.image):
        size = int(sh("docker", "image", "inspect", "--format", "{{.Size}}", image))
        print(f"| image `{image}` | {size} | {size / 1e6:.2f} |")
    listing = sh("docker", "run", "--rm", "--label", args.label, "--entrypoint", "/bin/ls",
                 args.image, "-l", "/bin/marionette", "/bin/jitter")
    for row in listing.splitlines():
        fields = row.split()
        print(f"| binary `{fields[-1]}` | {fields[4]} | {int(fields[4]) / 1e6:.2f} |")

    print("\n## Cold start (10 fresh containers, attach mode, Jitter off)\n")
    host, inside = [], []
    for _ in range(10):
        with Container(args.image, args.label) as c:
            host.append(c.wait_ready() * 1000)
            inside.append(c.init_startup_ms())
    print("| Measure | p50 ms | p95 ms | max ms |\n|---|---:|---:|---:|")
    print(f"| `docker run` to first answered `initialize` (host) | {spread(host)} |")
    print(f"| container start to `event=ready` (Docker log timestamps) | {spread(inside)} |")

    with Container(args.image, args.label) as c:
        c.wait_ready()

        def start_session():
            s = Session(c.name)
            s.initialize()
            s.close()

        print("\n## Session start (30 sessions against one container)\n")
        print("| Measure | p50 ms | p95 ms | max ms |\n|---|---:|---:|---:|")
        print(f"| `docker exec` to answered `initialize`, then close | "
              f"{spread(timed(start_session, 30))} |")

        s = Session(c.name)
        s.initialize()
        s.call("write", {"path": "notes/sample.txt", "content": "line\n" * 200})
        s.call("write", {"path": "notes/flip.txt", "content": "x" * 500 + "A" + "x" * 500})
        state = {"now": "A", "next": "B"}

        def flip():
            # One edit per sample: the marker alternates, so every call is a real replacement.
            s.call("edit", {"path": "notes/flip.txt", "old": state["now"],
                            "new": state["next"], "replace_all": False})
            state["now"], state["next"] = state["next"], state["now"]

        calls = [
            ("ping (no tool)", lambda: s.request("ping", {})),
            ("inspect", lambda: s.call("inspect", {})),
            ("list", lambda: s.call("list", {"path": "notes"})),
            ("read (1 KB file)", lambda: s.call("read", {"path": "notes/sample.txt"})),
            ("search", lambda: s.call("search", {"path": ".", "pattern": "line"})),
            ("write (1 KB, atomic, fsync)",
             lambda: s.call("write", {"path": "notes/out.txt", "content": "x" * 1000})),
            ("edit (1 KB file, atomic, fsync)", flip),
            ("run [\"true\"]",
             lambda: s.call("run", {"argv": ["true"], "cwd": ".", "timeout_s": 10})),
        ]
        print("\n## Tool call latency (200 calls each, one session, host round trip)\n")
        print("| Call | p50 ms | p95 ms | max ms |\n|---|---:|---:|---:|")
        for name, fn in calls:
            timed(fn, 5)
            print(f"| {name} | {spread(timed(fn, 200))} |")
        rss = s.call("run", {"argv": ["sh", "-c", "grep VmRSS /proc/1/status /proc/self/status"],
                             "cwd": ".", "timeout_s": 10})["content"][1]["text"]
        s.close()
        print(f"\ninit resident memory: `{rss.splitlines()[0].split(':', 2)[2].strip()}`")

    print("\n## Jitter inside (30 one-second windows)\n")
    with Container(args.image, args.label, jitter=args.jitter_config) as c:
        c.wait_ready()
        s = Session(c.name)
        s.initialize()
        seen, fields = set(), {"cpu_percent": [], "resident_bytes": [], "wakeup_lateness_us": []}
        collectors = None
        deadline = time.time() + 90
        while len(seen) < 30 and time.time() < deadline:
            answer = s.request("tools/call", {"name": "vitals", "arguments": {}})["result"]
            if not answer["isError"]:
                window = answer["content"][0]["text"].splitlines()[0]
                if window not in seen:
                    seen.add(window)
                    records = answer["structuredContent"]["records"]
                    collectors = len(records)
                    for record in records:
                        short = record["measurement"].replace("jitter.self.", "")
                        if short in fields:
                            got = record["fields"]
                            fields[short].append(float(got.get("p50", got.get("value"))))
            time.sleep(0.25)
        health = sh("docker", "exec", c.name, "/bin/marionette", "health")
        s.close()
        if len(seen) < 30:
            sys.exit(f"only {len(seen)} Jitter windows arrived in 90 s")
        print("| Measure | Value |\n|---|---:|")
        print(f"| windows observed through `vitals` | {len(seen)} |")
        print(f"| records per window | {collectors} |")
        print(f"| Jitter CPU, median of window medians, percent of one CPU | "
              f"{statistics.median(fields['cpu_percent']):.2f} |")
        print(f"| Jitter resident memory, max, MB | {max(fields['resident_bytes']) / 1e6:.2f} |")
        print(f"| Jitter wake-up lateness, median of window medians, microseconds | "
              f"{statistics.median(fields['wakeup_lateness_us']):.0f} |")
        print(f"| `marionette health` with Jitter on | {health} |")


if __name__ == "__main__":
    main()
