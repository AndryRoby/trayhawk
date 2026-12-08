"""Builds tests/fixtures/sample.jsonl: an entirely made-up Claude Code transcript sample.

The lines have the same shape as real transcript lines (parentUuid, message.content, tool_use.input,
tool_result.is_error, attachment, api-request-blob, message.id, requestId), but every path, id and text
is invented for the tests.

usage: python tests/fixtures/make_sample.py
"""
import json
import os

CWD = "C:\\Users\\Alice\\Project"
n = 0


def common(kind, ts):
    global n
    n += 1
    return {"parentUuid": f"00000000-0000-0000-0000-{n:012d}", "isSidechain": False, "type": kind, "timestamp": ts,
            "cwd": CWD, "sessionId": "11111111-2222-3333-4444-555555555555", "uuid": f"u-{n}"}


def assistant(ts, *blocks, message_id=None, request_id=None):
    o = common("assistant", ts)
    o["requestId"] = request_id or f"req_{n}"
    o["message"] = {"model": "model-x", "id": message_id or f"msg_{n}", "type": "message", "role": "assistant",
                    "content": list(blocks), "stop_reason": "tool_use",
                    "usage": {"input_tokens": 2, "output_tokens": 10}}
    return o


def tool(name, tool_input):
    return {"type": "tool_use", "id": f"toolu_{name}", "name": name, "input": tool_input, "caller": {"type": "direct"}}


def result(ts, text, error=False):
    o = common("user", ts)
    o["message"] = {"role": "user", "content": [{"tool_use_id": "toolu_x", "type": "tool_result", "content": text,
                                                 "is_error": error}]}
    return o


lines = [
    {"type": "session-owner", "accountUuid": "a", "organizationUuid": "b", "sessionId": "s"},
    {"type": "queue-operation", "operation": "enqueue", "sessionId": "s", "timestamp": "2026-12-07T18:24:32.853Z",
     "content": "x"},
    {**common("user", "2026-12-07T18:24:32.909Z"), "promptId": "p", "message": {"role": "user", "content":
        "Please build the weekly report exporter described in notes/exporter-demo-2026-12-07.md and finish it."}},
    {**common("attachment", "2026-12-07T18:24:32.910Z"), "attachment": {"type": "x", "content": "BLOB attachment"}},
    # two streamed chunks of one response share message.id and requestId
    assistant("2026-12-07T18:24:37.705Z", {"type": "thinking", "thinking": "SECRET-THOUGHT", "signature": "sig"},
              message_id="msg_stream_1", request_id="req_stream_1"),
    assistant("2026-12-07T18:24:37.900Z", {"type": "thinking", "thinking": "SECRET-THOUGHT 2", "signature": "sig"},
              message_id="msg_stream_1", request_id="req_stream_1"),
    assistant("2026-12-07T18:24:38.312Z", tool("Read", {"file_path": CWD + "\\docs\\tasks\\exporter-demo-2026-12-07.md"})),
    result("2026-12-07T18:24:38.400Z", "1\tfile contents"),
    assistant("2026-12-07T18:25:01.000Z", tool("Bash", {"command": "python check.py --quick", "description": "Checks the build status"})),
    assistant("2026-12-07T18:25:05.000Z", tool("Bash", {"command": "echo ghp_EXAMPLE0123456789abcdefABCDEF0123 > x.txt"})),
    result("2026-12-07T18:25:06.000Z", "Exit code 1\ncommand failed", error=True),
    {"type": "api-request-blob", "timestamp": "2026-12-07T18:25:07.000Z",
     "blob": json.dumps({"type": "assistant", "x": "BLOB"})},
    assistant("2026-12-07T18:25:10.000Z", {"type": "text", "text": "The account summary is shown in full.\nThis is the second line."}),
    assistant("2026-12-07T18:25:11.000Z", {"type": "thinking", "thinking": "SECRET-THOUGHT 3", "signature": "sig"}),
    assistant("2026-12-07T18:25:12.000Z", tool("Write", {"file_path": CWD + "\\src\\exporter.rs", "content": "SECRET CONTENT"})),
    assistant("2026-12-07T18:25:13.000Z", tool("Edit", {"file_path": CWD + "/src/render.rs", "old_string": "a", "new_string": "b"})),
    assistant("2026-12-07T18:25:14.000Z", tool("Grep", {"pattern": "pub fn", "path": CWD})),
    assistant("2026-12-07T18:25:15.000Z", tool("Agent", {"description": "review the layout", "prompt": "LONG PROMPT"})),
    assistant("2026-12-07T18:25:16.000Z", tool("WebSearch", {"query": "tray icon notification"})),
    assistant("2026-12-07T18:25:17.000Z", tool("WebFetch", {"url": "https://docs.example.org/en/api/overview?token=abc", "prompt": "x"})),
]

target = os.path.join(os.path.dirname(os.path.abspath(__file__)), "sample.jsonl")
with open(target, "w", encoding="utf-8", newline="\n") as f:
    for line in lines:
        f.write(json.dumps(line, ensure_ascii=False, separators=(",", ":")) + "\n")
print(f"{target}: {len(lines)} lines")
