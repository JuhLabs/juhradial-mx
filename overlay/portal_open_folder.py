#!/usr/bin/env python3
"""Choose a folder and open it with the desktop, using portals only."""
import os
import secrets
import sys
from urllib.parse import unquote, urlparse
from gi.repository import Gio, GLib

NAME = 'org.freedesktop.portal.Desktop'
PATH = '/org/freedesktop/portal/desktop'


def request(bus, interface, method, parameters, fds=None):
    token = parameters.unpack()[-1]['handle_token']
    sender = bus.get_unique_name()[1:].replace(':', '').replace('.', '_')
    path = f'/org/freedesktop/portal/desktop/request/{sender}/{token}'
    loop = GLib.MainLoop()
    result = []
    def response(_bus, _sender, _path, _iface, _signal, params):
        result.append(params.unpack())
        loop.quit()
    subscription = bus.signal_subscribe(NAME, 'org.freedesktop.portal.Request', 'Response', path,
                                       None, Gio.DBusSignalFlags.NONE, response)
    timer = GLib.timeout_add_seconds(120, lambda: (loop.quit(), False)[1])
    try:
        if fds is None:
            bus.call_sync(NAME, PATH, interface, method, parameters, None, 0, 5000, None)
        else:
            bus.call_with_unix_fd_list_sync(NAME, PATH, interface, method, parameters,
                                           None, 0, 5000, fds, None)
        if not result:
            loop.run()
        if not result:
            raise TimeoutError('Desktop portal did not respond')
        return result[0]
    finally:
        bus.signal_unsubscribe(subscription)
        context = GLib.MainContext.default()
        if context.find_source_by_id(timer):
            GLib.source_remove(timer)


def options(**values):
    return {'handle_token': GLib.Variant('s', 'juh' + secrets.token_hex(8)), **values}


def main():
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    status, result = request(bus, 'org.freedesktop.portal.FileChooser', 'OpenFile',
        GLib.Variant('(ssa{sv})', ('', 'Open a folder', options(directory=GLib.Variant('b', True)))))
    if status == 1:
        return 0
    if status != 0 or not result.get('uris'):
        raise ValueError('Folder selection failed')
    uri = urlparse(result['uris'][0])
    if uri.scheme != 'file' or uri.netloc not in ('', 'localhost'):
        raise ValueError('The portal did not return a local folder')
    fd = os.open(unquote(uri.path), os.O_RDONLY | os.O_DIRECTORY)
    try:
        fds = Gio.UnixFDList.new()
        index = fds.append(fd)
        status, _ = request(bus, 'org.freedesktop.portal.OpenURI', 'OpenFile',
            GLib.Variant('(sha{sv})', ('', index, options())), fds)
        if status not in (0, 1):
            raise ValueError('The desktop could not open the folder')
    finally:
        os.close(fd)
    return 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (OSError, ValueError, TimeoutError, GLib.Error) as error:
        print('Open folder failed:', error, file=sys.stderr)
        sys.exit(1)
