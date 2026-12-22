// SPDX-License-Identifier: GPL-3.0-or-later
//
// kwin-launch: starts a program the way Plasma's launchers (the application menu, KRunner, the
// task manager) start one: it asks KWin for an xdg-activation token for the program's app id
// (xdg_activation_v1, as KWindowSystem::requestXdgActivationToken does) and runs the program with
// the token in XDG_ACTIVATION_TOKEN. Used by the desktop tests to check that a second start of
// the my-drive window from a launcher raises the open window (DESIGN §4.1).
//
// A launcher's token request carries the launcher's own surface and the serial of the click
// that started it; this one has neither, so KWin grants it only as it grants a request from a
// trusted program with no window to compare against. The tests run KWin with
// KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 inside a throw-away container.
//
// Usage: kwin-launch APP_ID PROGRAM [ARGUMENT...]
//   APP_ID: 1 to 255 bytes of printable ASCII, the app id the token is asked for.
//
// Exit status: the program's own (kwin-launch replaces itself with it); 1 KWin, the protocol or
// the token is missing, KWin did not answer within TOKEN_TIMEOUT_MS in all, memory ran out, or
// the program cannot be run (the error is printed); 2 wrong command line (nothing is run).

#define _POSIX_C_SOURCE 200809L

#include <errno.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <wayland-client.h>

#include "xdg-activation-v1-client-protocol.h"

#define APP_ID_LIMIT 255

// How long KWin may take in all, from the first request to the token.
#define TOKEN_TIMEOUT_MS 5000

static struct xdg_activation_v1 *activation;
static char *token;
// KWin has announced all its globals.
static int announced;
// Memory ran out in a callback.
static int out_of_memory;

static void registry_global(void *data, struct wl_registry *registry, uint32_t name,
                            const char *interface, uint32_t version) {
    (void)data;
    (void)version;
    if (strcmp(interface, xdg_activation_v1_interface.name) == 0 && activation == NULL) {
        activation = wl_registry_bind(registry, name, &xdg_activation_v1_interface, 1);
        if (activation == NULL) {
            out_of_memory = 1;
        }
    }
}

static void registry_global_remove(void *data, struct wl_registry *registry, uint32_t name) {
    (void)data;
    (void)registry;
    (void)name;
}

static const struct wl_registry_listener REGISTRY_LISTENER = {
    .global = registry_global,
    .global_remove = registry_global_remove,
};

static void sync_done(void *data, struct wl_callback *callback, uint32_t serial) {
    (void)data;
    (void)serial;
    wl_callback_destroy(callback);
    announced = 1;
}

static const struct wl_callback_listener SYNC_LISTENER = {
    .done = sync_done,
};

static void token_done(void *data, struct xdg_activation_token_v1 *object, const char *value) {
    (void)data;
    (void)object;
    free(token);
    token = strdup(value);
    if (token == NULL) {
        out_of_memory = 1;
    }
}

static const struct xdg_activation_token_v1_listener TOKEN_LISTENER = {
    .done = token_done,
};

static long long now_ms(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (long long)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

static int globals_announced(void) {
    return announced;
}

static int token_came(void) {
    return token != NULL;
}

// Reads and dispatches events until `done` says so, KWin failed, memory ran out, or `deadline`
// passed. 0 when `done`.
static int wait_until(struct wl_display *display, int (*done)(void), long long deadline) {
    while (!done() && !out_of_memory) {
        while (wl_display_prepare_read(display) != 0) {
            if (wl_display_dispatch_pending(display) < 0) {
                fprintf(stderr, "kwin-launch: the Wayland connection failed: %s\n", strerror(errno));
                return 1;
            }
        }
        if (done() || out_of_memory) {
            wl_display_cancel_read(display);
            break;
        }
        if (wl_display_flush(display) < 0 && errno != EAGAIN) {
            wl_display_cancel_read(display);
            fprintf(stderr, "kwin-launch: the Wayland connection failed: %s\n", strerror(errno));
            return 1;
        }
        const long long left = deadline - now_ms();
        if (left <= 0) {
            wl_display_cancel_read(display);
            fprintf(stderr, "kwin-launch: KWin did not answer within %d ms\n", TOKEN_TIMEOUT_MS);
            return 1;
        }
        struct pollfd wanted = { .fd = wl_display_get_fd(display), .events = POLLIN };
        const int ready = poll(&wanted, 1, (int)left);
        if (ready < 0 && errno != EINTR) {
            wl_display_cancel_read(display);
            fprintf(stderr, "kwin-launch: cannot wait for KWin: %s\n", strerror(errno));
            return 1;
        }
        if (ready > 0) {
            if (wl_display_read_events(display) < 0) {
                fprintf(stderr, "kwin-launch: the Wayland connection failed: %s\n", strerror(errno));
                return 1;
            }
        } else {
            wl_display_cancel_read(display);
        }
        if (wl_display_dispatch_pending(display) < 0) {
            fprintf(stderr, "kwin-launch: the Wayland connection failed: %s\n", strerror(errno));
            return 1;
        }
    }
    if (out_of_memory) {
        fprintf(stderr, "kwin-launch: out of memory\n");
        return 1;
    }
    return 0;
}

// `object`, or the end of the program when libwayland could not make it (memory ran out).
static void *made(void *object) {
    if (object == NULL) {
        fprintf(stderr, "kwin-launch: out of memory\n");
        exit(1);
    }
    return object;
}

static int valid_app_id(const char *app_id) {
    size_t length = strlen(app_id);
    if (length == 0 || length > APP_ID_LIMIT) {
        return 0;
    }
    for (size_t index = 0; index < length; index++) {
        if (app_id[index] < 0x20 || app_id[index] > 0x7e) {
            return 0;
        }
    }
    return 1;
}

int main(int argc, char **argv) {
    if (argc < 3 || !valid_app_id(argv[1])) {
        fprintf(stderr, "usage: kwin-launch APP_ID PROGRAM [ARGUMENT...]\n");
        return 2;
    }
    struct wl_display *display = wl_display_connect(NULL);
    if (display == NULL) {
        fprintf(stderr, "kwin-launch: cannot connect to the Wayland display\n");
        return 1;
    }
    const long long deadline = now_ms() + TOKEN_TIMEOUT_MS;
    struct wl_registry *registry = made(wl_display_get_registry(display));
    wl_registry_add_listener(registry, &REGISTRY_LISTENER, NULL);
    struct wl_callback *sync = made(wl_display_sync(display));
    wl_callback_add_listener(sync, &SYNC_LISTENER, NULL);
    if (wait_until(display, globals_announced, deadline) != 0) {
        return 1;
    }
    if (activation == NULL) {
        fprintf(stderr, "kwin-launch: the compositor offers no xdg_activation_v1\n");
        return 1;
    }
    struct xdg_activation_token_v1 *request =
        made(xdg_activation_v1_get_activation_token(activation));
    xdg_activation_token_v1_add_listener(request, &TOKEN_LISTENER, NULL);
    xdg_activation_token_v1_set_app_id(request, argv[1]);
    xdg_activation_token_v1_commit(request);
    if (wait_until(display, token_came, deadline) != 0) {
        return 1;
    }
    xdg_activation_token_v1_destroy(request);
    xdg_activation_v1_destroy(activation);
    wl_registry_destroy(registry);
    wl_display_disconnect(display);
    if (setenv("XDG_ACTIVATION_TOKEN", token, 1) != 0) {
        fprintf(stderr, "kwin-launch: cannot set XDG_ACTIVATION_TOKEN: %s\n", strerror(errno));
        return 1;
    }
    free(token);
    execvp(argv[2], &argv[2]);
    fprintf(stderr, "kwin-launch: cannot run %s: %s\n", argv[2], strerror(errno));
    return 1;
}
