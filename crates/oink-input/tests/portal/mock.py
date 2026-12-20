"""Private D-Bus fixture. Entry point always creates an isolated bus without activation."""
import os
import base64
from pathlib import Path
import ctypes
import tempfile
import subprocess
import sys
import threading

if not __debug__:
    raise RuntimeError('The fixture requires Python assertions')
if __name__ == '__main__' and len(sys.argv) == 1:
    here = Path(__file__).resolve()
    for name in ('DBUS_SESSION_BUS_ADDRESS', 'DISPLAY', 'WAYLAND_DISPLAY', 'XDG_RUNTIME_DIR'):
        os.environ.pop(name, None)
    for case in ('cancel', 'partial', 'geometry'):
        subprocess.run(['dbus-run-session', '--config-file=' + str(here.with_name('private.conf')),
                        '--', sys.executable, str(here), '--private', case], check=True)
    sys.exit(0)

import dbus
from dbus.lowlevel import SignalMessage, MethodReturnMessage, ErrorMessage
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

assert sys.argv[1] == '--private' and 'DBUS_SESSION_BUS_ADDRESS' in os.environ
case = sys.argv[2]
DBusGMainLoop(set_as_default=True)
bus = dbus.SessionBus(private=True)
for name in ('org.freedesktop.portal.Desktop', 'org.gnome.ScreenSaver', 'org.oink.PrivateFixture'):
    assert bus.request_name(name, 4) == 1
loop = GLib.MainLoop()
root = '/org/freedesktop/portal/desktop'
rd, ic = root + '/session/rd', root + '/session/ic'
portal = 'org.freedesktop.portal.'
seen = []
readers = {}
build = tempfile.TemporaryDirectory()
lib = build.name + '/fixture.so'
subprocess.run(['cc', '-shared', '-fPIC', '-I' + os.environ.get('EIS_INCLUDE', '/usr/include/libei-1.0'),
                str(Path(__file__).with_name('seat.c')), '-o', lib, '-l:libeis.so.1'], check=True)
eis = ctypes.CDLL(lib)
eis.dispatch_events.restype = None
GLib.io_add_watch(eis.start_server(), GLib.IO_IN, lambda *_: eis.dispatch_events() is None)
formats = {}
transfers = {}
transitions = []
errors = []
status = [1]


def signal(path, interface, member, signature, *args):
    msg = SignalMessage(path, portal + interface, member)
    msg.append(*args, signature=signature)
    bus.send_message(msg)


def handle(_, msg):
    if msg.get_type() != 1:
        return
    name, args = msg.get_member(), msg.get_args_list()
    iface = msg.get_interface().split('.')[-1]
    key = iface + '.' + name
    seen.append(key)

    def reply(signature='', *values):
        result = MethodReturnMessage(msg)
        if signature:
            result.append(*values, signature=signature)
        bus.send_message(result)

    def request(results, code=0):
        token = (args[1] if name == 'SetPointerBarriers' else args[-1])['handle_token']
        path = root + '/request/' + msg.get_sender()[1:].replace('.', '_') + '/' + token
        reply('o', path)
        signal(path, 'Request', 'Response', 'ua{sv}', code, results)

    try:
        signatures = {'GetActive': '', 'CreateSession': 'a{sv}', 'CreateSession2': 'a{sv}',
                      'Start': 'osa{sv}', 'SetPointerBarriers': 'oa{sv}aa{sv}u', 'SelectionRead': 'os',
                      'SelectionWrite': 'ou', 'SelectionWriteDone': 'oub', 'Close': '',
                      'NotifyPointerMotionAbsolute': 'oa{sv}udd', 'NotifyPointerMotion': 'oa{sv}dd',
                      'NotifyPointerButton': 'oa{sv}iu', 'NotifyKeyboardKeycode': 'oa{sv}iu',
                      'NotifyPointerAxis': 'oa{sv}dd', 'NotifyPointerAxisDiscrete': 'oa{sv}ui'}
        version = 2 if case == 'geometry' else 1
        if key == 'Properties.Get':
            assert args == [portal + 'InputCapture', 'version'] and msg.get_signature() == 'ss'
            reply('v', dbus.UInt32(version))
            return dbus.lowlevel.HANDLER_RESULT_HANDLED
        if key == 'InputCapture.CreateSession':
            assert version == 1 and msg.get_signature() == 'sa{sv}'
            assert args[0] == '' and args[1]['capabilities'] == 3 and args[1]['session_handle_token']
            request({'session_handle': dbus.ObjectPath(ic), 'capabilities': dbus.UInt32(3)})
            return dbus.lowlevel.HANDLER_RESULT_HANDLED
        assert msg.get_signature() == signatures.get(name, 'oa{sv}'), (key, msg.get_signature())
        if args and isinstance(args[0], dbus.ObjectPath):
            assert args[0] == (ic if iface == 'InputCapture' else rd)
        if name == 'GetActive':
            reply('b', False)
        elif name == 'CreateSession':
            request({'session_handle': dbus.String(rd)})
        elif name == 'CreateSession2':
            assert version == 2
            reply('a{sv}', {'session_handle': dbus.ObjectPath(ic)})
        elif name in ('SelectDevices', 'SelectSources'):
            assert args[1]['types'] == (3 if name == 'SelectDevices' else 1)
            request({})
        elif key == 'RemoteDesktop.Start':
            assert 'Clipboard.RequestClipboard' in seen
            streams = dbus.Array([(42, {'position': dbus.Struct((-1920, 0), signature='ii'),
                                        'size': dbus.Struct((1920, 1200), signature='ii')})], signature='(ua{sv})')
            first = seen.count(key) == 1
            if first and case == 'geometry':
                streams = dbus.Array([(42, {})], signature='(ua{sv})')
            devices = 1 if first and case == 'partial' else 3
            request({'devices': dbus.UInt32(devices), 'streams': streams, 'clipboard_enabled': True},
                    1 if first and case == 'cancel' else 0)
            if seen.count(key) > 1:
                signal(root, 'Clipboard', 'SelectionOwnerChanged', 'oa{sv}', rd,
                       {'mime_types': dbus.Array(list(formats) or ['text/plain'], signature='s'), 'session_is_owner': False})
        elif key == 'InputCapture.Start':
            assert version == 2
            assert args[2]['capabilities'] == 3
            request({'capabilities': dbus.UInt32(3)})
        elif name == 'ConnectToEIS':
            fd = eis.new_client()
            reply('h', dbus.types.UnixFd(fd))
            os.close(fd)
        elif name == 'GetZones':
            request({'zones': dbus.Array([(1920, 1200, -1920, 0)], signature='(uuii)'), 'zone_set': dbus.UInt32(89)})
        elif name == 'SetPointerBarriers':
            assert args[3] == 89 and len(args[2]) == 4
            assert (0, 0, 0, 1199) in [tuple(b['position']) for b in args[2]]
            request({'failed_barriers': dbus.Array([], signature='u')})
        elif name == 'Enable':
            if seen.count(key) == 1:
                bus.send_message(ErrorMessage(msg, 'org.freedesktop.DBus.Error.AccessDenied', 'mock denied'))
            else:
                reply()
                signal(root, 'InputCapture', 'Activated', 'oa{sv}', ic,
                       {'activation_id': dbus.UInt32(87), 'cursor_position': dbus.Struct((14., 91.), signature='dd')})
            if seen.count(key) == 2:
                GLib.timeout_add(20, eis.emit_frame)
        elif name == 'Release':
            assert args[1]['activation_id'] == 87 and tuple(args[1]['cursor_position']) == (-1., 91.)
            reply()
            signal(root, 'InputCapture', 'Deactivated', 'oa{sv}', ic, {'activation_id': dbus.UInt32(87)})
        elif name == 'NotifyPointerMotionAbsolute':
            assert tuple(args[2:]) == (42, 12., 48.)
            reply()
        elif name == 'NotifyKeyboardKeycode' and args[2] == 999:
            bus.send_message(ErrorMessage(msg, 'org.freedesktop.DBus.Error.AccessDenied', 'mock denied'))
        elif name in ('NotifyKeyboardKeycode', 'NotifyPointerButton'):
            transitions.append(tuple(args[2:]))
            reply()
        elif name == 'SelectionRead':
            r, w = os.pipe()
            os.write(w, formats[args[1]] if formats else '本地 mock'.encode())
            os.close(w)
            reply('h', dbus.types.UnixFd(r))
            os.close(r)
        elif name == 'SetSelection':
            expected = formats.copy() if formats else {'text/plain': '远端 mock'.encode()}
            if formats:
                expected['x-special/gnome-copied-files'] = b'copy\n' + formats['text/uri-list']
            assert sorted(args[1]['mime_types']) == sorted(expected)
            reply()
            for serial, (mime, payload) in enumerate(expected.items(), 76):
                transfers[serial] = payload
                signal(root, 'Clipboard', 'SelectionTransfer', 'osu', rd, mime, serial)
        elif name == 'SelectionWrite':
            assert args[1] in transfers
            r, w = os.pipe()
            readers[args[1]] = r
            reply('h', dbus.types.UnixFd(w))
            os.close(w)
        elif name == 'SelectionWriteDone':
            assert args[2] and os.read(readers[args[1]], 4096) == transfers.pop(args[1])
            os.close(readers.pop(args[1]))
            reply()
            if not transfers:
                if formats and case == 'partial':
                    bus.release_name('org.freedesktop.portal.Desktop')
                else:
                    signal(rd, 'Session', 'Closed', 'a{sv}', {})
        elif name in ('Close', 'RequestClipboard', 'Disable') or name.startswith('Notify'):
            reply()
        else:
            raise AssertionError(key)
    except Exception as error:
        errors.append((key, repr(error)))
        bus.send_message(ErrorMessage(msg, 'org.freedesktop.DBus.Error.Failed', repr(error)))
    return dbus.lowlevel.HANDLER_RESULT_HANDLED


def run():
    try:
        status[0] = subprocess.call(['cargo', 'test', '--locked', '--offline', '-p', 'oink-input', '--lib',
                                     'private_portal_roundtrip', '--', '--ignored', '--nocapture'])
        if status[0] == 0:
            status[0] = 1
            sample = Path(build.name) / '文件 a.txt'
            sample.write_bytes(b'abc')
            formats.update({
                'text/plain;charset=utf-8': '中文 fixture'.encode(),
                'text/html': b'<b>abc</b>', 'application/rtf': br'{\rtf1 test}',
                'image/png': base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='),
                'text/uri-list': (sample.as_uri() + '\r\n').encode(),
            })
            status[0] = subprocess.call(['cargo', 'test', '--locked', '--offline', '-p', 'oink-clipboard',
                                         '--test', 'linux_portal', '--', '--ignored', '--nocapture'],
                                        env=dict(os.environ, OINK_TEST_BUS_OWNER=bus.get_unique_name()))
    finally:
        GLib.idle_add(loop.quit)


bus.add_message_filter(handle)
threading.Thread(target=run).start()
loop.run()
print('Private D-Bus calls:', case, seen)
assert not errors, errors
assert status[0] == 0 and seen.count('Clipboard.SelectionWriteDone') == 7 and 'InputCapture.Release' in seen

assert transitions == [(30, 1), (272, 1), (272, 0), (30, 0)], transitions
