// Synthetic receiver test. The only transport is an anonymous libeis socket pair.
#include <assert.h>
#include <libeis.h>
#include <stddef.h>

static struct eis *server;
static struct eis_device *device;

int start_server(void) {
    server = eis_new(NULL);
    assert(server && eis_setup_backend_fd(server) == 0);
    return eis_get_fd(server);
}

int new_client(void) { return eis_backend_fd_add_client(server); }

void dispatch_events(void) {
    eis_dispatch(server);
    struct eis_event *event;
    while ((event = eis_get_event(server))) {
        switch (eis_event_get_type(event)) {
        case EIS_EVENT_CLIENT_CONNECT: {
            struct eis_client *client = eis_event_get_client(event);
            assert(!eis_client_is_sender(client));
            eis_client_connect(client);
            struct eis_seat *seat = eis_client_new_seat(client, "fixture");
            eis_seat_configure_capability(seat, EIS_DEVICE_CAP_POINTER);
            eis_seat_configure_capability(seat, EIS_DEVICE_CAP_KEYBOARD);
            eis_seat_add(seat);
            eis_seat_unref(seat);
            break;
        }
        case EIS_EVENT_SEAT_BIND:
            // Teardown can send a second bind dropping all capabilities.
            if (device) break;
            assert(eis_event_seat_has_capability(event, EIS_DEVICE_CAP_POINTER));
            assert(eis_event_seat_has_capability(event, EIS_DEVICE_CAP_KEYBOARD));
            device = eis_seat_new_device(eis_event_get_seat(event));
            eis_device_configure_name(device, "Oink test");
            eis_device_configure_capability(device, EIS_DEVICE_CAP_POINTER);
            eis_device_configure_capability(device, EIS_DEVICE_CAP_KEYBOARD);
            eis_device_add(device);
            eis_device_resume(device);
            break;
        default: break;
        }
        eis_event_unref(event);
    }
}

int emit_frame(void) {
    if (!device) return 1;
    eis_device_start_emulating(device, 86);
    eis_device_pointer_motion(device, 100, 100);
    eis_device_frame(device, eis_now(server));
    eis_device_stop_emulating(device);
    eis_device_start_emulating(device, 87);
    eis_device_pointer_motion(device, 7, -2);
    eis_device_keyboard_key(device, 30, true);
    eis_device_keyboard_key(device, 30, false);
    eis_device_frame(device, eis_now(server));
    eis_device_stop_emulating(device);
    return 0;
}
