#!/usr/bin/env python3
"""Several jobs down one connection, and how each ended.

jobs.py BUS STEP...   STEP: seconds to wait | Method:unit | cancel:N (the N-th job)
Prints the jobs' results in the order of the calls, "none" for one that didn't
end within 15 s of the last step, "refused" for a call that got an error.
"""
import sys
import time

from gi.repository import Gio, GLib

DEST = "org.freedesktop.systemd1"
MANAGER = DEST + ".Manager"
flags = Gio.DBusConnectionFlags
bus = Gio.DBusConnection.new_for_address_sync(
    sys.argv[1], flags.AUTHENTICATION_CLIENT | flags.MESSAGE_BUS_CONNECTION, None, None)
results = {}


def removed(_c, _s, _p, _i, _n, args):
    _id, job, _unit, result = args.unpack()
    results[job] = result


bus.signal_subscribe(None, MANAGER, "JobRemoved", None, None, 0, removed)


def call(member, args):
    return bus.call_sync(DEST, "/org/freedesktop/systemd1", MANAGER, member, args, None, 0, 10000, None)


def run(seconds, done=lambda: False):
    end = time.time() + seconds
    while time.time() < end and not done():
        while GLib.MainContext.default().iteration(False):
            pass
        time.sleep(0.01)


jobs = []
for step in sys.argv[2:]:
    what, _, arg = step.partition(":")
    if what == "cancel":
        call("CancelJob", GLib.Variant("(u)", (int(jobs[int(arg) - 1].rsplit("/", 1)[1]),)))
    elif arg:
        try:
            jobs.append(call(what, GLib.Variant("(ss)", (arg, "replace"))).unpack()[0])
        except GLib.Error:
            jobs.append("refused")
    else:
        run(float(what))
run(15, lambda: all(j in results or j == "refused" for j in jobs))
print(*[j if j == "refused" else results.get(j, "none") for j in jobs])
