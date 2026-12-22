// SPDX-License-Identifier: GPL-3.0-or-later
//
// kwin-key: types keys into KWin through its fake-input Wayland protocol
// (org_kde_kwin_fake_input), the way a remote desktop or an on-screen keyboard does. Used by the
// desktop tests to drive the my-drive window with real key events that go through the
// compositor, its keymap and its focus handling.
//
// KWin offers the protocol only to programs it trusts; the tests run KWin with
// KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 inside a throw-away container.
//
// Usage: kwin-key CHORD...
//   Each CHORD is one or more key names joined by '+', such as "tab", "space", "ctrl+w".
//   The keys of a chord are pressed in order and released in reverse order; chords are typed one
//   after the other, 150 ms apart. The chord "park" moves the pointer to the bottom right corner
//   of the screen instead, out of the window's way (no hover). "press:NAME" and "release:NAME"
//   press or release one key alone, and "wait:MS" waits, so a key can be held across others
//   (for example "press:alt tab wait:2000 release:alt" shows the window switcher for 2 seconds).
//   Keys still held when the program ends are released by KWin with the device.
//
//   A chord's key names are joined by single '+' signs and none is empty ("ctrl++w", "+tab" and
//   "tab+" are refused); wait:MS takes digits only, 0 to 60000.
//
// Exit status: 0 typed, 1 KWin or the protocol is missing or the connection to it failed (the
// error is printed), 2 wrong command line (nothing is typed).

// nanosleep() is POSIX, not C17.
#define _POSIX_C_SOURCE 200809L

#include <errno.h>
#include <linux/input-event-codes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <wayland-client.h>

#include "fake-input-client-protocol.h"

// keyboard_key was added in version 4 of the protocol.
#define KEYBOARD_VERSION 4
#define MAX_KEYS 8

static const struct {
    const char *name;
    unsigned int code;
} KEYS[] = {
    {"tab", KEY_TAB},         {"space", KEY_SPACE},     {"enter", KEY_ENTER},
    {"return", KEY_ENTER},    {"escape", KEY_ESC},      {"ctrl", KEY_LEFTCTRL},
    {"shift", KEY_LEFTSHIFT}, {"alt", KEY_LEFTALT},     {"super", KEY_LEFTMETA},
    {"w", KEY_W},             {"q", KEY_Q},             {"n", KEY_N},
    {"comma", KEY_COMMA},     {"f5", KEY_F5},           {"f6", KEY_F6},
    {"up", KEY_UP},           {"down", KEY_DOWN},       {"left", KEY_LEFT},
    {"right", KEY_RIGHT},     {"slash", KEY_SLASH},
};

static struct org_kde_kwin_fake_input *fake_input;

static void on_global(void *data, struct wl_registry *registry, uint32_t name,
                      const char *interface, uint32_t version) {
    (void)data;
    if (strcmp(interface, org_kde_kwin_fake_input_interface.name) == 0 &&
        version >= KEYBOARD_VERSION) {
        fake_input = wl_registry_bind(registry, name, &org_kde_kwin_fake_input_interface,
                                      KEYBOARD_VERSION);
    }
}

static void on_global_remove(void *data, struct wl_registry *registry, uint32_t name) {
    (void)data;
    (void)registry;
    (void)name;
}

static const struct wl_registry_listener REGISTRY_LISTENER = {on_global, on_global_remove};

// Moves the pointer far enough to reach the bottom right corner of any screen.
#define PARK "park"
#define PARK_DISTANCE 20000
// The longest wait:MS, and its number of digits.
#define MAX_WAIT_MS 60000L
#define MAX_WAIT_DIGITS 5

// One command-line token, parsed.
enum action { PARK_POINTER, PRESS, RELEASE, WAIT, CHORD };

struct step {
    enum action action;
    unsigned int codes[MAX_KEYS];
    int count;
    long wait_ms;
};

// The key code of the `length` characters at `name`; -1 when no key has that name.
static int key_code(const char *name, size_t length, unsigned int *code) {
    if (length == 0) {
        return -1;
    }
    for (size_t i = 0; i < sizeof KEYS / sizeof KEYS[0]; i++) {
        if (strlen(KEYS[i].name) == length && strncmp(KEYS[i].name, name, length) == 0) {
            *code = KEYS[i].code;
            return 0;
        }
    }
    return -1;
}

// The token's text after `prefix`, or NULL when it does not start with it.
static const char *after(const char *token, const char *prefix) {
    size_t length = strlen(prefix);
    return strncmp(token, prefix, length) == 0 ? token + length : NULL;
}

// Parses the milliseconds of a "wait:MS" token: digits only, from 0 to MAX_WAIT_MS; -1 otherwise
// (no sign, no spaces, nothing after the number).
static long parse_wait(const char *text) {
    size_t length = strlen(text);
    if (length == 0 || length > MAX_WAIT_DIGITS) {
        return -1;
    }
    long value = 0;
    for (size_t i = 0; i < length; i++) {
        if (text[i] < '0' || text[i] > '9') {
            return -1;
        }
        value = value * 10 + (text[i] - '0');
    }
    return value <= MAX_WAIT_MS ? value : -1;
}

// Parses a chord: key names joined by single '+' signs, none of them empty ("ctrl++w", "+tab"
// and "tab+" are wrong), at most MAX_KEYS of them.
static int parse_chord(const char *text, struct step *step) {
    step->count = 0;
    const char *name = text;
    for (;;) {
        const char *plus = strchr(name, '+');
        size_t length = plus != NULL ? (size_t)(plus - name) : strlen(name);
        if (step->count == MAX_KEYS ||
            key_code(name, length, &step->codes[step->count]) != 0) {
            return -1;
        }
        step->count++;
        if (plus == NULL) {
            return 0;
        }
        name = plus + 1;
    }
}

// Parses one command-line token; on a wrong one prints why and returns -1.
static int parse_step(const char *token, struct step *step) {
    const char *rest;
    if (strcmp(token, PARK) == 0) {
        step->action = PARK_POINTER;
        return 0;
    }
    if ((rest = after(token, "press:")) != NULL || (rest = after(token, "release:")) != NULL) {
        step->action = token[0] == 'p' ? PRESS : RELEASE;
        step->count = 1;
        if (key_code(rest, strlen(rest), &step->codes[0]) != 0) {
            fprintf(stderr, "kwin-key: unknown key: %s\n", token);
            return -1;
        }
        return 0;
    }
    if ((rest = after(token, "wait:")) != NULL) {
        step->action = WAIT;
        step->wait_ms = parse_wait(rest);
        if (step->wait_ms < 0) {
            fprintf(stderr, "kwin-key: wait takes 0 to %ld milliseconds, in digits: %s\n",
                    MAX_WAIT_MS, token);
            return -1;
        }
        return 0;
    }
    step->action = CHORD;
    if (parse_chord(token, step) != 0) {
        fprintf(stderr,
                "kwin-key: a chord is up to %d known key names joined by single '+' signs: "
                "'%s'\n",
                MAX_KEYS, token);
        return -1;
    }
    return 0;
}

static void pause_ms(long milliseconds) {
    struct timespec delay = {milliseconds / 1000, (milliseconds % 1000) * 1000000L};
    while (nanosleep(&delay, &delay) != 0 && errno == EINTR) {
    }
}

// A round trip to the compositor; when the connection has failed, prints why and returns -1.
static int roundtrip(struct wl_display *display) {
    if (wl_display_roundtrip(display) >= 0) {
        return 0;
    }
    int error = wl_display_get_error(display);
    if (error == EPROTO) {
        const struct wl_interface *interface = NULL;
        uint32_t id = 0;
        uint32_t code = wl_display_get_protocol_error(display, &interface, &id);
        fprintf(stderr, "kwin-key: the compositor sent protocol error %u on %s@%u\n", code,
                interface != NULL ? interface->name : "an unknown object", id);
    } else {
        fprintf(stderr, "kwin-key: the Wayland connection failed: %s\n", strerror(error));
    }
    return -1;
}

// Sends one key event and waits for the compositor to have it.
static int send_key(struct wl_display *display, unsigned int code, uint32_t state) {
    org_kde_kwin_fake_input_keyboard_key(fake_input, code, state);
    return roundtrip(display);
}

// Plays the steps; -1 when the connection fails.
static int play(struct wl_display *display, const struct step *steps, int count) {
    for (int s = 0; s < count; s++) {
        const struct step *step = &steps[s];
        switch (step->action) {
        case PARK_POINTER:
            org_kde_kwin_fake_input_pointer_motion(fake_input, wl_fixed_from_int(PARK_DISTANCE),
                                                   wl_fixed_from_int(PARK_DISTANCE));
            if (roundtrip(display) != 0) {
                return -1;
            }
            pause_ms(150);
            break;
        case PRESS:
        case RELEASE:
            if (send_key(display, step->codes[0],
                         step->action == PRESS ? WL_KEYBOARD_KEY_STATE_PRESSED
                                               : WL_KEYBOARD_KEY_STATE_RELEASED) != 0) {
                return -1;
            }
            pause_ms(150);
            break;
        case WAIT:
            pause_ms(step->wait_ms);
            break;
        case CHORD:
            for (int i = 0; i < step->count; i++) {
                if (send_key(display, step->codes[i], WL_KEYBOARD_KEY_STATE_PRESSED) != 0) {
                    return -1;
                }
                pause_ms(20);
            }
            for (int i = step->count - 1; i >= 0; i--) {
                if (send_key(display, step->codes[i], WL_KEYBOARD_KEY_STATE_RELEASED) != 0) {
                    return -1;
                }
                pause_ms(20);
            }
            pause_ms(150);
            break;
        }
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "usage: kwin-key CHORD... (for example: tab space ctrl+w)\n");
        return 2;
    }
    // Check the whole command line before typing anything.
    struct step *steps = calloc((size_t)(argc - 1), sizeof *steps);
    if (steps == NULL) {
        fprintf(stderr, "kwin-key: out of memory\n");
        return 1;
    }
    for (int arg = 1; arg < argc; arg++) {
        if (parse_step(argv[arg], &steps[arg - 1]) != 0) {
            free(steps);
            return 2;
        }
    }

    struct wl_display *display = wl_display_connect(NULL);
    if (display == NULL) {
        fprintf(stderr, "kwin-key: cannot connect to the Wayland display\n");
        free(steps);
        return 1;
    }
    int status = 1;
    struct wl_registry *registry = wl_display_get_registry(display);
    wl_registry_add_listener(registry, &REGISTRY_LISTENER, NULL);
    if (roundtrip(display) != 0) {
        goto done;
    }
    if (fake_input == NULL) {
        fprintf(stderr, "kwin-key: the compositor offers no org_kde_kwin_fake_input v%d\n",
                KEYBOARD_VERSION);
        goto done;
    }
    org_kde_kwin_fake_input_authenticate(fake_input, "my-drive desktop tests",
                                         "types keys into the window under test");
    if (roundtrip(display) != 0 || play(display, steps, argc - 1) != 0) {
        goto done;
    }
    status = 0;

done:
    if (fake_input != NULL) {
        // Only the client-side proxy: the destroy request is newer than the version bound here.
        wl_proxy_destroy((struct wl_proxy *)fake_input);
    }
    wl_registry_destroy(registry);
    if (status == 0 && roundtrip(display) != 0) {
        status = 1;
    }
    wl_display_disconnect(display);
    free(steps);
    return status;
}
