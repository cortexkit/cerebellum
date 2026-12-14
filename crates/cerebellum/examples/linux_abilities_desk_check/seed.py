"""Embedded fixture writer; only the approved Rust probe starts this helper."""

import os
import re
import sys
from threading import Timer

# Running this file directly would bypass the Rust probe's cleanup guard.
if sys.argv[0] != "-c" or os.environ.get("CK_DESK_PROBE_APPROVED") != "1":
    sys.exit(2)

try:
    import gi

    gi.require_version("EDataServer", "1.2")
    from gi.repository import EDataServer, Gio, GLib
except (ImportError, ValueError):
    sys.exit(3)


PREFIX = "ck-scratch-"
LOCAL_PARENT = "local-stub"
SOURCE_ID = re.compile(r"ck-scratch-[0-9]+-[0-9]+-(calendar|tasks|contacts)")
EXTENSIONS = (
    EDataServer.SOURCE_EXTENSION_CALENDAR,
    EDataServer.SOURCE_EXTENSION_TASK_LIST,
    EDataServer.SOURCE_EXTENSION_ADDRESS_BOOK,
)


def label(uid):
    return f"CK Desk Probe {uid}"


def registry(cancel):
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, cancel)
    (names,) = bus.call_sync(
        "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
        "ListNames", None, GLib.VariantType.new("(as)"), Gio.DBusCallFlags.NONE, 3000, cancel,
    ).unpack()
    if not any(name.startswith("org.gnome.evolution.dataserver.Sources") for name in names):
        raise RuntimeError("no running EDS registry")
    return EDataServer.SourceRegistry.new_sync(cancel)


def seed(reg, ids, cancel):
    gi.require_version("ECal", "2.0")
    gi.require_version("ICalGLib", "3.0")
    gi.require_version("EBook", "1.2")
    gi.require_version("EBookContacts", "1.2")
    from gi.repository import EBook, EBookContacts, ECal, ICalGLib

    if (len(ids) != 3 or len(set(ids)) != 3
            or any(not uid.endswith("-" + suffix) for uid, suffix in zip(ids, ("calendar", "tasks", "contacts")))
            or any(src.get_uid().startswith(PREFIX) for src in reg.list_sources(None))):
        raise RuntimeError("unexpected scratch IDs or existing scratch sources")
    if reg.ref_source(LOCAL_PARENT) is None:
        raise RuntimeError("EDS local source parent missing")

    for uid, extension in zip(ids, EXTENSIONS):
        source = EDataServer.Source.new_with_uid(uid, None)
        source.set_display_name(label(uid))
        source.set_parent(LOCAL_PARENT)
        source.set_enabled(True)
        source.get_extension(extension).set_backend_name("local")
        if not reg.commit_source_sync(source, cancel):
            raise RuntimeError("source creation failed")

    sources = []
    for uid, extension in zip(ids, EXTENSIONS):
        source = reg.ref_source(uid)
        if (source is None or source.get_uid() != uid or source.get_display_name() != label(uid)
                or source.get_parent() != LOCAL_PARENT or not source.has_extension(extension)
                or source.get_extension(extension).get_backend_name() != "local"):
            raise RuntimeError("source is not the expected local fixture")
        sources.append(source)

    calendar = ECal.Client.connect_sync(sources[0], ECal.ClientSourceType.EVENTS, 5, cancel)
    for key, title, day, hour, extra in (
        ("alpha", "Fixture Alpha", "01", 9, ""),
        ("beta", "Fixture Beta", "01", 11, ""),
        ("repeat", "Fixture Repeat", "02", 9, "RRULE:FREQ=DAILY;COUNT=2\r\n"),
    ):
        event = ICalGLib.Component.new_from_string(
            f"BEGIN:VEVENT\r\nUID:{ids[0]}-{key}\r\nDTSTAMP:20300101T000000Z\r\n"
            f"DTSTART:203001{day}T{hour:02}0000Z\r\nDTEND:203001{day}T{hour + 1:02}0000Z\r\n"
            f"SUMMARY:{title}\r\nLOCATION:Fixture Room\r\nDESCRIPTION:Fixture note\r\n{extra}END:VEVENT\r\n"
        )
        created, _ = calendar.create_object_sync(event, 0, cancel)
        if not created:
            raise RuntimeError("event creation failed")

    tasks = ECal.Client.connect_sync(sources[1], ECal.ClientSourceType.TASKS, 5, cancel)
    for key, title, day, status in (
        ("open", "Fixture Open", "01", "STATUS:NEEDS-ACTION\r\n"),
        ("done", "Fixture Done", "02", "STATUS:COMPLETED\r\nCOMPLETED:20300102T100000Z\r\n"),
    ):
        task = ICalGLib.Component.new_from_string(
            f"BEGIN:VTODO\r\nUID:{ids[1]}-{key}\r\nDTSTAMP:20300101T000000Z\r\n"
            f"DUE:203001{day}T120000Z\r\nSUMMARY:{title}\r\nDESCRIPTION:Fixture task\r\n{status}END:VTODO\r\n"
        )
        created, _ = tasks.create_object_sync(task, 0, cancel)
        if not created:
            raise RuntimeError("task creation failed")

    book = EBook.BookClient.connect_sync(sources[2], 5, cancel)
    for name in ("Alpha", "Beta", "Gamma"):
        contact = EBookContacts.Contact.new_from_vcard(
            f"BEGIN:VCARD\r\nVERSION:3.0\r\nN:Fixture;{name};;;\r\nFN:{name} Fixture\r\n"
            f"ORG:Fixture Organization\r\nEMAIL;TYPE=work:{name.lower()}@example.invalid\r\nEND:VCARD\r\n"
        )
        created, _ = book.add_contact_sync(contact, 0, cancel)
        if not created:
            raise RuntimeError("contact creation failed")


def remove(reg, ids, cancel):
    failed = False
    for uid in ids:
        source = reg.ref_source(uid)
        if source is None:
            continue
        # EDS removal also removes descendants. Never remove a source that
        # another registered source depends on, even if its own UID matches.
        if (source.get_uid() != uid or source.get_display_name() != label(uid)
                or source.get_parent() != LOCAL_PARENT
                or any(child.get_parent() == uid for child in reg.list_sources(None))):
            failed = True
            continue
        try:
            if not source.remove_sync(cancel):
                failed = True
        except GLib.Error:
            failed = True
    return not failed


def main(action, ids):
    if any(not SOURCE_ID.fullmatch(uid) for uid in ids):
        return 2
    cancel = Gio.Cancellable.new()
    timer = Timer(20, cancel.cancel)
    timer.daemon = True
    timer.start()
    try:
        try:
            reg = registry(cancel)
        except (GLib.Error, RuntimeError):
            return 4
        if action == "list" and not ids:
            for source in reg.list_sources(None):
                uid = source.get_uid()
                if uid.startswith(PREFIX):
                    # The other end only needs a validated UID or a marker to
                    # report that an unrelated scratch source was found.
                    print(uid if SOURCE_ID.fullmatch(uid) else "ck-scratch-foreign")
        elif action == "seed":
            try:
                seed(reg, ids, cancel)
            except (ImportError, ValueError):
                return 3
            except (GLib.Error, RuntimeError, TypeError):
                return 5
        elif action == "remove":
            return 0 if remove(reg, ids, cancel) else 6
        else:
            return 2
        return 0
    finally:
        timer.cancel()


sys.exit(main(sys.argv[1], sys.argv[2:]))
