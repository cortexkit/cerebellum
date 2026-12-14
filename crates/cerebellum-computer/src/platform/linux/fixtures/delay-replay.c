#define _DEFAULT_SOURCE
#include <X11/Xlib.h>
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

/* Openbox's first ReplayPointer hands the press to the target. Delay just
   that handoff so the test can post the release while the pointer is frozen. */
int XAllowEvents(Display *display, int mode, Time time) {
    static int held;
    int (*real)(Display *, int, Time) = dlsym(RTLD_NEXT, "XAllowEvents");
    if (!real)
        abort();
    if (mode == ReplayPointer && !held) {
        const char *setting = getenv("CK_GTK_REPLAY_DELAY_US");
        useconds_t delay = setting ? (useconds_t)strtoul(setting, NULL, 10) : 750000;
        held = 1;
        fprintf(stderr, "test hook: holding first Openbox ReplayPointer for %u us\n", (unsigned)delay);
        usleep(delay);
        fprintf(stderr, "test hook: allowing first Openbox ReplayPointer\n");
    }
    return real(display, mode, time);
}
