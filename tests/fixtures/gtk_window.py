#!/usr/bin/env python3
"""GTK3 window for the live AT-SPI test. Prints READY, CLICKED, TEXT:<value>."""
import sys

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import GLib, Gtk  # noqa: E402


def say(line):
    print(line, flush=True)


win = Gtk.Window(title="cu-atspi fixture")
win.set_default_size(400, 300)
win.move(120, 80)
win.connect("destroy", Gtk.main_quit)
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
win.add(box)

button = Gtk.Button(label="Press me")
button.connect("clicked", lambda *_: say("CLICKED"))
box.pack_start(button, False, False, 0)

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

win.show_all()
GLib.timeout_add(700, lambda: (say("READY"), False)[1])
Gtk.main()
sys.exit(0)
