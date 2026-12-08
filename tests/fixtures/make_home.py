"""Build a made-up home folder for deterministic TrayHawk snapshots.

usage: python -I make_home.py <home> [--now UNIX] [--data <data dir>] [--waiting]

Creates three accounts (.claude, .claude-work, .claude-billing), each with 8 sessions in the last three days,
one long running session in .claude (300 steps, every tool, thinking, an error, multi-line text, an image
read and a subagent), a .claude.json with a made-up e-mail and, with --data, a limits file for .claude.
Every text and path is invented. Times are relative to --now, file times are set with os.utime, so the
same arguments always give the same folder.
"""
import json
import os
import struct
import sys
import time
import zlib

DEFAULT_NOW = 1796670000  # 2026-12-07 19:00:00 UTC
PROJECTS = {"demo-app": r"C:\work\demo-app", "notes": r"C:\work\notes"}

PROMPTS = [
    "Add a dark mode toggle to the settings page and remember the choice",
    "Why does the login form submit twice on slow networks?",
    "Write unit tests for the date parser, including leap years",
    "Refactor the upload handler so it streams instead of buffering",
    "Summarize the open issues labeled bug and group them by area",
    "Update the README with the new install steps",
    "Find out why the CI build takes eight minutes now",
    "Rename the config module and fix every import",
    "Draft release notes for version 2.4 from the merged pull requests",
    "Make the table header sticky on small screens",
    "Check the API client for missing timeouts",
    "Translate the error messages into plain language",
    "Add pagination to the search results endpoint",
    "Clean up unused CSS in the dashboard",
    "Profile the image resizer and make it faster",
    "Set up a nightly job that exports the report as CSV",
    "Review the database migration for the orders table",
    "Fix the flaky end to end test for checkout",
    "Add keyboard shortcuts to the editor toolbar",
    "Explain how the caching layer decides what to evict",
    "Port the build script from shell to Python",
    "Write a short guide for new contributors",
    "Investigate the memory growth in the worker process",
]

FILES = ["src/app.ts", "src/settings.ts", "src/api/client.ts", "src/parser.rs", "tests/parser_test.rs", "README.md",
         "package.json", "src/components/Table.tsx", "scripts/build.py", "docs/guide.md"]


def iso(t):
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(t)) + ".000Z"


def fingerprint(path):
    """FNV-1a 64 over the normalized folder path (same rules as the app)."""
    p = os.path.abspath(path)
    if p.startswith("\\\\?\\"):
        p = p[4:]
    p = p.replace("/", "\\")
    while "\\\\" in p:
        p = p.replace("\\\\", "\\")
    if len(p) > 3 and p.endswith("\\"):
        p = p.rstrip("\\")
    h = 0xcbf29ce484222325
    for b in p.lower().encode("utf-8"):
        h ^= b
        h = (h * 0x100000001b3) & 0xFFFFFFFFFFFFFFFF
    return f"{h:016x}"


def png(w, h):
    """A small gradient PNG built with the standard library only."""
    rows = bytearray()
    for y in range(h):
        rows.append(0)
        for x in range(w):
            rows += bytes((40 + 180 * x // w, 90 + 120 * y // h, 200 - 120 * x // w))

    def chunk(kind, data):
        c = struct.pack(">I", len(data)) + kind + data
        return c + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(bytes(rows), 9)) + chunk(b"IEND", b""))


class Transcript:
    def __init__(self, session_id, cwd, model, tag, big=False):
        self.lines = []
        self.sid = session_id
        self.cwd = cwd
        self.model = model
        self.tag = tag
        self.n = 0
        # API account: larger prompts and cache writes split into 5 minute and 1 hour (a visible part of the budget)
        self.big = big

    def _base(self, kind, t):
        self.n += 1
        return {"parentUuid": None, "isSidechain": False, "type": kind, "timestamp": iso(t), "cwd": self.cwd,
                "sessionId": self.sid, "uuid": f"{self.tag}-{self.n:04d}"}

    def user(self, t, content):
        o = self._base("user", t)
        o["message"] = {"role": "user", "content": content}
        self.lines.append(o)

    def assistant(self, t, block):
        o = self._base("assistant", t)
        i = self.n
        o["requestId"] = f"req_{self.tag}_{i:04d}"
        o["message"] = {"model": self.model, "id": f"msg_{self.tag}_{i:04d}", "type": "message", "role": "assistant",
                        "content": [block], "stop_reason": "tool_use" if block["type"] == "tool_use" else "end_turn",
                        "usage": {"input_tokens": 6 + i % 40, "output_tokens": 120 + (i * 37) % 900,
                                  "cache_creation_input_tokens": 800 + (i * 53) % 4000,
                                  "cache_read_input_tokens": 20000 + (i * 911) % 60000}}
        if self.big:
            u = o["message"]["usage"]
            u["input_tokens"] *= 1500
            w5, w1h = 6000 + (i * 71) % 9000, 2000 + (i * 29) % 4000
            u["cache_creation_input_tokens"] = w5 + w1h
            u["cache_creation"] = {"ephemeral_5m_input_tokens": w5, "ephemeral_1h_input_tokens": w1h}
        self.lines.append(o)

    def tool(self, t, name, inp, result="ok", error=False):
        tid = f"toolu_{self.tag}_{self.n + 1:04d}"
        self.assistant(t, {"type": "tool_use", "id": tid, "name": name, "input": inp})
        self.user(t + 2, [{"tool_use_id": tid, "type": "tool_result", "content": result, "is_error": error}])

    def thinking(self, t):
        self.assistant(t, {"type": "thinking", "thinking": "Considering the next step.", "signature": "sig"})

    def text(self, t, s):
        self.assistant(t, {"type": "text", "text": s})

    def write(self, path):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8", newline="\n") as f:
            for o in self.lines:
                f.write(json.dumps(o, ensure_ascii=False, separators=(",", ":")) + "\n")


def tool_step(tr, t, k, home):
    """One step of kind k (cycles through every tool the window knows)."""
    f = FILES[k % len(FILES)]
    full = PROJECTS["demo-app"] + "\\" + f.replace("/", "\\")
    kinds = [
        lambda: tr.tool(t, "Read", {"file_path": full}, "1\tline one"),
        lambda: tr.tool(t, "Grep", {"pattern": "fn parse_date", "path": PROJECTS["demo-app"]}, "src/parser.rs"),
        lambda: tr.tool(t, "Edit", {"file_path": full, "old_string": "a", "new_string": "b"}),
        lambda: tr.tool(t, "Bash", {"command": "npm test -- --runInBand", "description": "Run the test suite"},
                        "Tests: 48 passed, 48 total"),
        lambda: tr.thinking(t),
        lambda: tr.tool(t, "Glob", {"pattern": "src/**/*.test.ts"}, "src/app.test.ts"),
        lambda: tr.tool(t, "Write", {"file_path": full, "content": "x"}),
        lambda: tr.tool(t, "WebSearch", {"query": "date parsing edge cases leap seconds"}, "results"),
        lambda: tr.tool(t, "WebFetch", {"url": "https://developer.mozilla.org/en-US/docs/Web/API", "prompt": "x"}, "page"),
        lambda: tr.tool(t, "MultiEdit", {"file_path": full, "edits": []}),
        lambda: tr.text(t, "The parser now accepts both formats.\nRemaining work:\n- update the docs\n- add a changelog entry"),
        lambda: tr.tool(t, "Bash", {"command": "cargo build --release 2>&1 | tail -n 20"}, "Finished"),
        lambda: tr.tool(t, "TodoWrite", {"todos": []}),
        lambda: tr.tool(t, "Skill", {"skill": "code-review"}),
        lambda: tr.tool(t, "ToolSearch", {"query": "select:WebFetch"}),
        lambda: tr.tool(t, "PowerShell", {"command": "Get-ChildItem -Recurse src | Measure-Object", "description": "Count source files"}),
        lambda: tr.tool(t, "NotebookEdit", {"notebook_path": PROJECTS["demo-app"] + "\\notebooks\\explore.ipynb"}),
        lambda: tr.tool(t, "mcp__browser__screenshot", {"url": "http://localhost:3000"}),
        lambda: tr.tool(t, "Task", {"description": "Check the docs for broken links", "prompt": "x"}),
    ]
    kinds[k % len(kinds)]()


def short_session(path, sid, cwd, model, tag, prompt, start, steps, home, big=False):
    tr = Transcript(sid, cwd, model, tag, big)
    tr.lines.append({"type": "queue-operation", "operation": "enqueue", "sessionId": sid, "timestamp": iso(start - 1), "content": prompt})
    tr.user(start, prompt)
    t = start + 4
    for k in range(steps):
        tool_step(tr, t, k * 7 + len(prompt), home)
        t += 25
    tr.text(t, "Done. " + prompt.split(" ")[0] + " is finished and the tests pass.")
    tr.write(path)
    return t


def long_session(path, sid, cwd, tag, start, home):
    """300 steps: every tool, thinking, an error, multi-line text, an image read and a subagent."""
    tr = Transcript(sid, cwd, "claude-opus-5-5", tag)
    tr.user(start, "Rework the report exporter: stream rows, add CSV and JSON output, and keep the old API working")
    t = start + 5
    image = os.path.join(home, "Pictures", "diagram.png")
    agent_start = None
    for k in range(296):
        if k == 120:
            tr.tool(t, "Read", {"file_path": image}, "image")
        elif k == 90:
            tr.tool(t, "Bash", {"command": "cargo test exporter", "description": "Run the exporter tests"},
                    "Exit code 101\nthread 'exporter::tests::csv_header' panicked: left: 3, right: 4", error=True)
        elif k == 60:
            tr.tool(t, "Agent", {"description": "Review the exporter changes", "prompt": "x", "subagent_type": "general-purpose"}, "review done")
            agent_start = t
        elif k == 200:
            tr.tool(t, "Workflow", {"script": "x"}, "done")
        elif k == 250:
            tr.tool(t, "StructuredOutput", {"ok": True})
        else:
            tool_step(tr, t, k, home)
        t += 15
    tr.write(path)
    # subagent transcript next to the session: <session>\subagents\agent-<id>.jsonl and .meta.json
    sub = os.path.join(path[:-len(".jsonl")], "subagents")
    agent = Transcript(sid, cwd, "claude-sonnet-5-5", tag + "a")
    agent.user(agent_start + 1, "Review the exporter changes and list problems")
    at = agent_start + 3
    for k in range(18):
        tool_step(agent, at, k * 5, home)
        at += 9
    agent.text(at, "Two problems: the header row is written twice, and the JSON writer does not escape tabs.")
    ap = os.path.join(sub, "agent-a7f3c91e2b4d.jsonl")
    agent.write(ap)
    with open(os.path.join(sub, "agent-a7f3c91e2b4d.meta.json"), "w", encoding="utf-8", newline="\n") as f:
        json.dump({"agentType": "general-purpose", "description": "Review the exporter changes"}, f)
    os.utime(ap, (at, at))
    return t


def main():
    a = sys.argv[1:]
    if not a or a[0].startswith("-"):
        print(__doc__)
        return 2
    home = os.path.abspath(a[0])
    now = int(a[a.index("--now") + 1]) if "--now" in a else DEFAULT_NOW
    data = os.path.abspath(a[a.index("--data") + 1]) if "--data" in a else None
    os.makedirs(home, exist_ok=True)

    pictures = os.path.join(home, "Pictures")
    os.makedirs(pictures, exist_ok=True)
    with open(os.path.join(pictures, "diagram.png"), "wb") as f:
        f.write(png(640, 360))
    with open(os.path.join(home, ".claude.json"), "w", encoding="utf-8", newline="\n") as f:
        json.dump({"oauthAccount": {"emailAddress": "alice@example.com"}, "numStartups": 12}, f)
    os.makedirs(os.path.join(home, ".claude-empty"), exist_ok=True)  # no projects folder: not an account

    # (account, model, end offsets in hours before now)
    accounts = [
        (".claude", "claude-opus-5-5", [None, 2, 5, 9, 20, 26, 40, 55]),
        (".claude-work", "claude-sonnet-5-5", [0.17, 3, 6, 12, 23, 30, 47, 60]),
        (".claude-billing", "claude-opus-5-5", [0.75, 4, 8, 15, 28, 36, 50, 66]),
    ]
    p = 0
    for ai, (acc, model, ends) in enumerate(accounts):
        dirs = set()
        for si, h in enumerate(ends):
            proj = "demo-app" if si % 3 != 2 else "notes"
            cwd = PROJECTS[proj]
            pdir = os.path.join(home, acc, "projects", "C--work-" + proj)
            dirs.add(pdir)
            sid = f"{ai + 1:08x}-0000-4000-8000-{si + 1:012x}"
            path = os.path.join(pdir, sid + ".jsonl")
            tag = f"{ai}{si}"
            if h is None:
                start = now - 30 - 296 * 15 - 5
                end = long_session(path, sid, cwd, tag, start, home)
                mt = now - 30
            else:
                steps = 6 + (si * 5 + ai * 3) % 10
                end_t = int(now - h * 3600)
                start = end_t - steps * 25 - 10
                short_session(path, sid, cwd, model, tag, PROMPTS[p % len(PROMPTS)], start, steps, home, big=acc == ".claude-billing")
                mt = end_t
                p += 1
            os.utime(path, (mt, mt))
        for d in dirs:
            os.utime(d, (now - 30, now - 30))

    if data:
        lim = os.path.join(data, "limits")
        os.makedirs(lim, exist_ok=True)
        cfg = os.path.join(home, ".claude")
        doc = {
            "version": 1, "config_dir": cfg, "written_at": now - 120, "session_id": "00000001-0000-4000-8000-000000000001",
            "model_id": "claude-opus-5-5", "model_name": "Opus", "session_cost_usd": 1.2345,
            "five_hour": {"used_percentage": 23.5, "resets_at": now + 2 * 3600 + 900, "updated_at": now - 120},
            "seven_day": {"used_percentage": 41.2, "resets_at": now + 3 * 86400 + 4 * 3600, "updated_at": now - 120},
        }
        with open(os.path.join(lim, fingerprint(cfg) + ".json"), "w", encoding="utf-8", newline="\n") as f:
            json.dump(doc, f, indent=2)
    if data and "--waiting" in a:
        # hook events of the long running session in .claude: it waits for approval since now - 20 s
        # (its transcript was last written at now - 30 s)
        ev = os.path.join(data, "events")
        os.makedirs(ev, exist_ok=True)
        cfg = os.path.join(home, ".claude")
        sid = "00000001-0000-4000-8000-000000000001"
        lines = [(now - 3600, "SessionStart"), (now - 300, "UserPromptSubmit"), (now - 20, "PermissionRequest")]
        with open(os.path.join(ev, fingerprint(cfg) + ".jsonl"), "w", encoding="utf-8", newline="\n") as f:
            for t, name in lines:
                f.write(json.dumps({"v": 1, "time_ms": t * 1000, "session_id": sid, "hook_event_name": name},
                                   separators=(",", ":")) + "\n")
    print(home)
    return 0


if __name__ == "__main__":
    sys.exit(main())
