#!/usr/bin/env python3
"""A player that only pretends, for the ignored test in ../src/linux/media.rs. From the top folder:

dbus-run-session -- sh -c 'python3 crates/platform/tests/fake_player.py & cargo test -p smooth-platform on_the_bus -- --ignored'
"""
import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

PATH, PLAYER = "/org/mpris/MediaPlayer2", "org.mpris.MediaPlayer2.Player"


class Fake(dbus.service.Object):
    def __init__(self, bus):
        super().__init__(bus, PATH)
        self.song, self.status, self.position = 1, "Playing", 0
        self.name = dbus.service.BusName("org.mpris.MediaPlayer2.fake.instance1", bus)

    def properties(self, interface):
        if interface != PLAYER:
            return {"DesktopEntry": "fake-player"}
        metadata = {
            "mpris:trackid": dbus.ObjectPath(f"/fake/{self.song}"),
            "mpris:length": dbus.Int64(200_000_000),
            "xesam:title": f"Song {self.song}",
            "xesam:artist": dbus.Array(["A", "B"], signature="s"),
        }
        can = {k: True for k in ("CanPlay", "CanPause", "CanGoNext", "CanGoPrevious", "CanSeek", "CanControl")}
        return {"PlaybackStatus": self.status, "Position": dbus.Int64(self.position), "Metadata": dbus.Dictionary(metadata, signature="sv"), **can}

    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature="s", out_signature="a{sv}")
    def GetAll(self, interface):
        return self.properties(interface)

    @dbus.service.signal(dbus.PROPERTIES_IFACE, signature="sa{sv}as")
    def PropertiesChanged(self, interface, changed, gone):
        pass

    @dbus.service.signal(PLAYER, signature="x")
    def Seeked(self, position):
        pass

    def changed(self):
        self.PropertiesChanged(PLAYER, self.properties(PLAYER), [])

    @dbus.service.method(PLAYER)
    def PlayPause(self):
        self.status = "Paused" if self.status == "Playing" else "Playing"
        self.changed()

    @dbus.service.method(PLAYER)
    def Next(self):
        self.song, self.position = self.song + 1, 0
        self.changed()

    @dbus.service.method(PLAYER, in_signature="ox")
    def SetPosition(self, track, position):
        if track == f"/fake/{self.song}":
            self.position = int(position)
            self.Seeked(dbus.Int64(self.position))


DBusGMainLoop(set_as_default=True)
fake = Fake(dbus.SessionBus())
GLib.MainLoop().run()
