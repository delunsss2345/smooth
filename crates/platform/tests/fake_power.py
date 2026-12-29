#!/usr/bin/env python3
"""UPower, power-profiles-daemon and logind that only pretend, for the ignored test in ../src/linux/power.rs.
It runs the command it is given while it serves. From the top folder:

dbus-run-session -- sh -c 'DBUS_SYSTEM_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS exec python3 crates/platform/tests/fake_power.py cargo test -p smooth-platform from_the_fake -- --ignored'
"""
import subprocess
import sys

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

PROFILES = "org.freedesktop.UPower.PowerProfiles"
SESSION = "org.freedesktop.login1.Session"


class Fake(dbus.service.Object):
    def __init__(self, bus, path, properties):
        super().__init__(bus, path)
        self.properties = properties

    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature="s", out_signature="a{sv}")
    def GetAll(self, interface):
        return self.properties

    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature="ssv")
    def Set(self, interface, name, value):
        self.properties[name] = value

    @dbus.service.method(SESSION, in_signature="ssu")
    def SetBrightness(self, subsystem, name, value):
        self.properties["Asked"] = f"{subsystem} {name} {value}"


def main():
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SystemBus()
    names = [dbus.service.BusName(n, bus) for n in ("org.freedesktop.UPower", PROFILES, "org.freedesktop.login1")]
    u = dbus.UInt32
    Fake(bus, "/org/freedesktop/UPower", {"OnBattery": True})
    device = {"Type": u(2), "IsPresent": True, "Percentage": 42.0, "State": u(2), "TimeToEmpty": dbus.Int64(5400)}
    Fake(bus, "/org/freedesktop/UPower/devices/DisplayDevice", device)
    Fake(bus, "/org/freedesktop/UPower/PowerProfiles", {"ActiveProfile": "balanced"})
    Fake(bus, "/org/freedesktop/login1/session/auto", {})
    loop = GLib.MainLoop()
    child = subprocess.Popen(sys.argv[1:])
    GLib.timeout_add(100, lambda: child.poll() is None or loop.quit())
    loop.run()
    sys.exit(child.returncode)


if __name__ == "__main__":
    main()
