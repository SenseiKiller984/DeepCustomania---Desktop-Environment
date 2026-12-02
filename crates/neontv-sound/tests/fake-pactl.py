#!/usr/bin/env python3
"""A stand-in for `pactl` in tests: the sound server's state lives in the
JSON file named by FAKE_PACTL_STATE; every command NeonMixer uses reads or
changes it, and `subscribe` reports each change to the file."""
import json
import os
import sys
import time

STATE = os.environ["FAKE_PACTL_STATE"]


def load():
    with open(STATE) as f:
        return json.load(f)


def save(s):
    tmp = STATE + ".tmp"
    with open(tmp, "w") as f:
        json.dump(s, f)
    os.replace(tmp, STATE)


def vol(fraction):
    v = round(fraction * 65536)
    return {"front-left": {"value": v, "value_percent": f"{round(fraction * 100)}%"},
            "front-right": {"value": v, "value_percent": f"{round(fraction * 100)}%"}}


def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)


def find(items, key, ident):
    for it in items:
        if str(it.get(key)) == str(ident):
            return it
    fail(f"Failure: No such entity ({ident})")


def percent(arg):
    if not arg.endswith("%"):
        fail("Invalid volume specification")
    return int(arg[:-1]) / 100.0


def mute(item, arg):
    item["mute"] = (not item["mute"]) if arg == "toggle" else arg in ("1", "true", "yes", "on")


args = sys.argv[1:]
if args[:2] == ["-f", "json"]:
    args = args[2:]
    s = load()
    if args == ["info"]:
        print(json.dumps({"server_name": "PulseAudio (on PipeWire 1.2.0)",
                          "default_sink_name": s["default_sink"], "default_source_name": s["default_source"]}))
    elif args[0] == "list":
        what = {"sinks": "sinks", "sources": "sources", "sink-inputs": "sink_inputs",
                "source-outputs": "source_outputs"}[args[1]]
        print(json.dumps(s[what]))
    sys.exit(0)

cmd = args[0]
if cmd == "subscribe":
    last = os.stat(STATE).st_mtime_ns
    while True:
        time.sleep(0.1)
        now = os.stat(STATE).st_mtime_ns
        if now != last:
            last = now
            print("Event 'change' on sink #55", flush=True)

s = load()
if cmd == "set-default-sink":
    find(s["sinks"], "name", args[1])
    s["default_sink"] = args[1]
elif cmd == "set-default-source":
    find(s["sources"], "name", args[1])
    s["default_source"] = args[1]
elif cmd == "set-sink-volume":
    find(s["sinks"], "name", args[1])["volume"] = vol(percent(args[2]))
elif cmd == "set-source-volume":
    find(s["sources"], "name", args[1])["volume"] = vol(percent(args[2]))
elif cmd == "set-sink-input-volume":
    find(s["sink_inputs"], "index", args[1])["volume"] = vol(percent(args[2]))
elif cmd == "set-source-output-volume":
    find(s["source_outputs"], "index", args[1])["volume"] = vol(percent(args[2]))
elif cmd == "set-sink-mute":
    mute(find(s["sinks"], "name", args[1]), args[2])
elif cmd == "set-source-mute":
    mute(find(s["sources"], "name", args[1]), args[2])
elif cmd == "set-sink-input-mute":
    mute(find(s["sink_inputs"], "index", args[1]), args[2])
elif cmd == "set-source-output-mute":
    mute(find(s["source_outputs"], "index", args[1]), args[2])
elif cmd == "move-sink-input":
    sink = find(s["sinks"], "name", args[2])
    find(s["sink_inputs"], "index", args[1])["sink"] = sink["index"]
else:
    fail(f"unknown command {cmd}")
save(s)
