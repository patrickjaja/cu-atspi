#!/usr/bin/env python3
"""GTK3 window for the live AT-SPI test. Prints READY, CLICKED, TEXT:<value>,
RENAMED, TWIN, LATE, REPLACED,
AGREE:<bool>, EXPANDED:<bool>, SELECTED:<row>, VALUE:<number>."""
import sys

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import GLib, Gtk  # noqa: E402


def say(line):
    print(line, flush=True)


win = Gtk.Window(title="cu-atspi fixture")
win.set_default_size(820, 560)
win.move(120, 80)
win.connect("destroy", Gtk.main_quit)
columns = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=12)
win.add(columns)
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
columns.pack_start(box, True, True, 0)
right = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
columns.pack_start(right, True, True, 0)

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

agree = Gtk.CheckButton(label="Agree")
agree.connect("toggled", lambda b: say("AGREE:" + str(b.get_active())))
box.pack_start(agree, False, False, 0)

# Right column: controls for ensure-*, set-value and scroll-to.
expander = Gtk.Expander(label="More options")
expander.add(Gtk.Label(label="Hidden detail"))
expander.connect(
    "notify::expanded", lambda e, _p: say("EXPANDED:" + str(e.get_expanded()))
)
right.pack_start(expander, False, False, 0)

rows = Gtk.ListBox()
rows.set_selection_mode(Gtk.SelectionMode.SINGLE)
for text in ("Row A", "Row B", "Row C"):
    row = Gtk.ListBoxRow()
    row.add(Gtk.Label(label=text))
    row.get_accessible().set_name(text)
    rows.add(row)
rows.connect(
    "row-selected",
    lambda _l, row: row is not None
    and say("SELECTED:" + row.get_accessible().get_name()),
)
right.pack_start(rows, False, False, 0)

combo = Gtk.ComboBoxText()
for text in ("Red", "Green", "Blue"):
    combo.append_text(text)
combo.set_active(0)
combo.get_accessible().set_name("Colour")
right.pack_start(combo, False, False, 0)

scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 0, 100, 1)
scale.set_value(10)
scale.get_accessible().set_name("Volume")
scale.connect("value-changed", lambda s: say("VALUE:" + str(int(s.get_value()))))
right.pack_start(scale, False, False, 0)

scroller = Gtk.ScrolledWindow()
scroller.set_min_content_height(60)
scroller.set_max_content_height(60)
scroller.set_propagate_natural_height(False)
inner = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
for n in range(1, 12):
    inner.pack_start(Gtk.Button(label="Row %d" % n), False, False, 0)
inner.pack_start(Gtk.Button(label="Bottom row"), False, False, 0)
scroller.add(inner)
right.pack_start(scroller, False, False, 0)
box.pack_start(Gtk.Label(label="Status: ready"), False, False, 0)


def replace_press(*_):
    # Destroy "Press me" and put an equal button (same label and accessible
    # id) in its place: the old ref stays on the bus, detached (null Parent).
    global button
    pos = box.child_get_property(button, "position")
    button.destroy()
    button = Gtk.Button(label="Press me")
    button.connect("clicked", lambda *_: say("CLICKED"))
    if hasattr(button.get_accessible(), "set_accessible_id"):
        button.get_accessible().set_accessible_id("press-me")
    box.pack_start(button, False, False, 0)
    box.reorder_child(button, pos)
    button.show()
    say("REPLACED")


swap = Gtk.Button(label="Swap the first button")
swap.connect("clicked", replace_press)
box.pack_start(swap, False, False, 0)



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
