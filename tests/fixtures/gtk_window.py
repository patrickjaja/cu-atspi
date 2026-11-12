#!/usr/bin/env python3
"""GTK3 window for the live AT-SPI test. Prints READY, CLICKED, TEXT:<value>,
RENAMED, TWIN, LATE."""
import sys

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import GLib, Gtk  # noqa: E402


def say(line):
    print(line, flush=True)


win = Gtk.Window(title="cu-atspi fixture")
win.set_default_size(500, 640)
win.move(120, 80)
win.connect("destroy", Gtk.main_quit)
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
win.add(box)

button = Gtk.Button(label="Press me")
button.connect("clicked", lambda *_: say("CLICKED"))
# AccessibleId needs ATK >= 2.34; without it the id reads as null.
if hasattr(button.get_accessible(), "set_accessible_id"):
    button.get_accessible().set_accessible_id("press-me")
box.pack_start(button, False, False, 0)

# Two controls with the same role and name: neither is unique.
for _ in range(2):
    twin = Gtk.Button(label="Twin")
    twin.connect("clicked", lambda *_: say("TWIN"))
    box.pack_start(twin, False, False, 0)


def rename(*_):
    win.set_title("cu-atspi fixture (renamed)")
    say("RENAMED")


rename_button = Gtk.Button(label="Rename window")
rename_button.connect("clicked", rename)
box.pack_start(rename_button, False, False, 0)

entry = Gtk.Entry()
entry.set_text("initial")
entry.get_accessible().set_name("Name field")
entry.connect("changed", lambda e: say("TEXT:" + e.get_text()))
box.pack_start(entry, False, False, 0)

# Labelled neutrally on purpose: redaction must come from the role alone.
secret = Gtk.Entry()
secret.set_visibility(False)
secret.set_text("hunter2-must-not-leak")
secret.get_accessible().set_name("Access field")
box.pack_start(secret, False, False, 0)

box.pack_start(Gtk.CheckButton(label="Agree"), False, False, 0)
box.pack_start(Gtk.Label(label="Status: ready"), False, False, 0)



def add_late_button():
    late = Gtk.Button(label="Late button")
    box.pack_start(late, False, False, 0)
    late.show()
    say("LATE")
    return False


win.show_all()
GLib.timeout_add(700, lambda: (say("READY"), False)[1])
# Appears 1 s after READY: something to wait for.
GLib.timeout_add(1700, add_late_button)
Gtk.main()
sys.exit(0)
