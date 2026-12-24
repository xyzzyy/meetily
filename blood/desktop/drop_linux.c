/* Files that are dropped on the app's window, for `desktop.blood`. Blood's windows take none. On X11
 * a window can name another one, XdndProxy, that answers for it, so this does it from a connection
 * of its own. On Wayland only the window's own connection hears of files, so `app/linux.sh` makes
 * Blood pass them on to `meetily_desktop_files`. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <xcb/xcb.h>

#define OVER 1
#define AWAY 2
#define DROPPED 3
#define VERSION 5
#define DEEPEST 4       /* how far down a window manager may have put the window */
#define LONGEST (1 << 20) /* in words */

static int over, told;
static char *files; /* what was dropped, an address on each line */

enum { AWARE, PROXY, ENTER, POSITION, STATUS, LEAVE, DROP, FINISHED, SELECTION, COPY, TYPES, LIST, PROCESS, ATOMS };
static const char *const names[ATOMS] = {
    "XdndAware", "XdndProxy", "XdndEnter", "XdndPosition", "XdndStatus", "XdndLeave", "XdndDrop",
    "XdndFinished", "XdndSelection", "XdndActionCopy", "XdndTypeList", "text/uri-list", "_NET_WM_PID"};

static struct {
    xcb_connection_t *link;
    xcb_window_t root, proxy, window, source;
    xcb_atom_t atoms[ATOMS];
    int usable;
} x;

/* What a window's property holds, in words. The caller frees it. */
static xcb_get_property_reply_t *property(xcb_window_t window, xcb_atom_t name, xcb_atom_t type, uint32_t words) {
    return xcb_get_property_reply(x.link, xcb_get_property(x.link, 0, window, name, type, 0, words), NULL);
}

static int is_ours(xcb_window_t window) {
    xcb_get_property_reply_t *p = property(window, x.atoms[PROCESS], XCB_ATOM_CARDINAL, 1);
    int ours = p && xcb_get_property_value_length(p) == 4 && *(uint32_t *)xcb_get_property_value(p) == (uint32_t)getpid();
    free(p);
    return ours;
}

static xcb_window_t find(xcb_window_t in, int depth) {
    xcb_query_tree_reply_t *tree = xcb_query_tree_reply(x.link, xcb_query_tree(x.link, in), NULL);
    if (!tree) return 0;
    xcb_window_t *inside = xcb_query_tree_children(tree), found = 0;
    /* The newest are last. */
    for (int i = xcb_query_tree_children_length(tree); i-- > 0 && !found;) {
        if (is_ours(inside[i])) found = inside[i];
        else if (depth < DEEPEST) found = find(inside[i], depth + 1);
    }
    free(tree);
    return found;
}

static int join(void) {
    if (x.link) return !xcb_connection_has_error(x.link);
    int number;
    x.link = xcb_connect(NULL, &number);
    if (xcb_connection_has_error(x.link)) return 0;
    xcb_intern_atom_cookie_t asked[ATOMS];
    for (int i = 0; i < ATOMS; i++) asked[i] = xcb_intern_atom(x.link, 0, (uint16_t)strlen(names[i]), names[i]);
    for (int i = 0; i < ATOMS; i++) {
        xcb_intern_atom_reply_t *a = xcb_intern_atom_reply(x.link, asked[i], NULL);
        if (a) x.atoms[i] = a->atom;
        free(a);
    }
    xcb_screen_iterator_t screens = xcb_setup_roots_iterator(xcb_get_setup(x.link));
    while (number-- > 0 && screens.rem > 1) xcb_screen_next(&screens);
    x.root = screens.data->root;
    x.proxy = xcb_generate_id(x.link);
    xcb_create_window(x.link, XCB_COPY_FROM_PARENT, x.proxy, x.root, -1, -1, 1, 1, 0, XCB_WINDOW_CLASS_INPUT_ONLY, XCB_COPY_FROM_PARENT, 0, NULL);
    return 1;
}

static void announce(xcb_window_t window) {
    uint32_t version = VERSION;
    xcb_change_property(x.link, XCB_PROP_MODE_REPLACE, window, x.atoms[AWARE], XCB_ATOM_ATOM, 32, 1, &version);
    xcb_change_property(x.link, XCB_PROP_MODE_REPLACE, window, x.atoms[PROXY], XCB_ATOM_WINDOW, 32, 1, &x.proxy);
}

/* Lets files be dropped on the app's window, which is new. */
void meetily_desktop_opened(void) {
    over = 0;
    if (!join()) return;
    x.window = find(x.root, 0);
    if (!x.window) return; /* it is on Wayland */
    announce(x.proxy);
    announce(x.window);
    xcb_flush(x.link);
}

static void answer(int kind, uint32_t yes, uint32_t third, uint32_t fifth) {
    xcb_client_message_event_t m = {.response_type = XCB_CLIENT_MESSAGE, .format = 32, .window = x.source, .type = x.atoms[kind]};
    m.data.data32[0] = x.window;
    m.data.data32[1] = yes;
    m.data.data32[2] = third;
    m.data.data32[4] = fifth;
    xcb_send_event(x.link, 0, x.source, XCB_EVENT_MASK_NO_EVENT, (const char *)&m);
}

/* Whether what is dragged has files. More than three kinds are in a property of the source. */
static int has_files(const uint32_t *data) {
    for (int i = 2; i < 5; i++) if (data[i] == x.atoms[LIST]) return 1;
    if (!(data[1] & 1)) return 0;
    int found = 0;
    xcb_get_property_reply_t *p = property(data[0], x.atoms[TYPES], XCB_ATOM_ATOM, 1024);
    if (p) {
        const xcb_atom_t *kinds = xcb_get_property_value(p);
        for (int i = 0; i < xcb_get_property_value_length(p) / 4; i++) found |= kinds[i] == x.atoms[LIST];
    }
    free(p);
    return found;
}

static void hear(const xcb_client_message_event_t *m) {
    const uint32_t *data = m->data.data32;
    if (m->type == x.atoms[ENTER]) {
        x.source = data[0];
        x.usable = has_files(data);
        over = x.usable;
    }
    if (data[0] != x.source) return;
    if (m->type == x.atoms[POSITION]) answer(STATUS, x.usable ? 3 : 0, 0, x.usable ? x.atoms[COPY] : 0);
    if (m->type == x.atoms[LEAVE]) over = 0;
    if (m->type == x.atoms[DROP]) {
        over = 0;
        if (x.usable) xcb_convert_selection(x.link, x.proxy, x.atoms[SELECTION], x.atoms[LIST], x.atoms[LIST], data[2]);
        else answer(FINISHED, 0, 0, 0);
    }
}

static void keep(const char *text, size_t size) {
    free(files);
    files = strndup(text, size);
}

static void receive(const xcb_selection_notify_event_t *s) {
    xcb_get_property_reply_t *p = s->property ? property(x.proxy, s->property, x.atoms[LIST], LONGEST) : NULL;
    int size = p ? xcb_get_property_value_length(p) : 0;
    if (size > 0) keep(xcb_get_property_value(p), (size_t)size);
    free(p);
    xcb_delete_property(x.link, x.proxy, x.atoms[LIST]);
    answer(FINISHED, size > 0, size > 0 ? x.atoms[COPY] : 0, 0);
}

/* What Blood hears on Wayland: whether files are over the window, and then what was dropped. */
void meetily_desktop_files(int32_t now, const char *text, size_t size) {
    over = now;
    if (size > 0) keep(text, size);
}

/* What has happened since the last time, or 0. */
int32_t meetily_desktop_drag(void) {
    xcb_generic_event_t *e;
    while (x.window && (e = xcb_poll_for_event(x.link))) {
        int kind = e->response_type & 0x7f;
        if (kind == XCB_CLIENT_MESSAGE) hear((xcb_client_message_event_t *)e);
        if (kind == XCB_SELECTION_NOTIFY) receive((xcb_selection_notify_event_t *)e);
        free(e);
        xcb_flush(x.link);
    }
    if (files) {
        told = 0;
        return DROPPED;
    }
    if (over == told) return 0;
    told = over;
    return over ? OVER : AWAY;
}

/* Hands over what was dropped, an address on each line. Returns how long it is, and keeps it when
 * that is more than `room`. */
uint64_t meetily_desktop_dropped(uint8_t *out, uint64_t room) {
    if (!files) return 0;
    size_t size = strlen(files);
    if (size <= room) {
        memcpy(out, files, size);
        free(files);
        files = NULL;
    }
    return size;
}
