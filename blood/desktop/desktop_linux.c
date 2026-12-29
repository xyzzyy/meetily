/* The desktop over D-Host, for `desktop.blood`: an icon in the tray (StatusNotifierItem) with a menu
 * (com.canonical.dbusmenu), notifications, and whether the user prefers dark windows. One thread
 * uses a connection, and nothing waits for an answer once it is open. */
#define _GNU_SOURCE /* for pipe2 */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <systemd/sd-bus.h>
#include <unistd.h>

#define ITEM_PATH "/StatusNotifierItem"
#define ITEM "org.kde.StatusNotifierItem"
#define MENU_PATH "/MenuBar"
#define MENU "com.canonical.dbusmenu"
#define WATCHER "org.kde.StatusNotifierWatcher"
#define PORTAL "org.freedesktop.portal.Desktop"
#define SETTINGS "org.freedesktop.portal.Settings"
#define ICON_SIZE 24
#define MOST_ITEMS 16
#define MOST_EVENTS 16
#define CLICKED (-2)
#define CHANGED (-3)
#define RUNNING 1 /* what `open` returns when the app runs already */

struct item {
    int32_t id;
    int enabled;
    char label[128]; /* a line when empty */
};

struct bus {
    sd_bus *bus;
    char name[64];
    struct item items[MOST_ITEMS];
    int count;
    uint32_t revision;
    int recording;
    int dark; /* -1 until the desktop has said */
    int tray;
    int32_t events[MOST_EVENTS];
    int waiting;
    uint32_t note; /* the last notification, which the next one replaces */
};

static struct bus *from(uint64_t handle) { return (struct bus *)(uintptr_t)handle; }

static void tell(struct bus *b, int32_t event) {
    if (b->waiting < MOST_EVENTS) b->events[b->waiting++] = event;
}

/* The icon: a red disc, with a white dot in it while recording. */
static int icon(struct bus *b, sd_bus_message *m) {
    uint8_t pixels[ICON_SIZE * ICON_SIZE * 4];
    for (int y = 0; y < ICON_SIZE; y++) {
        for (int x = 0; x < ICON_SIZE; x++) {
            int dx = 2 * x + 1 - ICON_SIZE, dy = 2 * y + 1 - ICON_SIZE, far = dx * dx + dy * dy;
            int in = far <= 21 * 21, dot = b->recording && far <= 9 * 9;
            uint8_t argb[4] = {in ? 255 : 0, in ? 220 : 0, dot ? 255 : in ? 38 : 0, dot ? 255 : in ? 38 : 0};
            if (dot) argb[1] = 255;
            memcpy(pixels + (y * ICON_SIZE + x) * 4, argb, 4);
        }
    }
    int r = sd_bus_message_open_container(m, 'a', "(iiay)");
    if (r >= 0) r = sd_bus_message_open_container(m, 'r', "iiay");
    if (r >= 0) r = sd_bus_message_append(m, "ii", ICON_SIZE, ICON_SIZE);
    if (r >= 0) r = sd_bus_message_append_array(m, 'y', pixels, sizeof pixels);
    if (r >= 0) r = sd_bus_message_close_container(m);
    return r < 0 ? r : sd_bus_message_close_container(m);
}

static int get_item(sd_bus *bus, const char *path, const char *interface, const char *name, sd_bus_message *m, void *data, sd_bus_error *e) {
    struct bus *b = data;
    (void)bus, (void)path, (void)interface, (void)e;
    if (!strcmp(name, "IconPixmap")) return icon(b, m);
    if (!strcmp(name, "ToolTip")) return sd_bus_message_append(m, "(sa(iiay)ss)", "", 0, "Meetily", b->recording ? "Recording" : "");
    if (!strcmp(name, "Menu")) return sd_bus_message_append(m, "o", MENU_PATH);
    if (!strcmp(name, "ItemIsMenu")) return sd_bus_message_append(m, "b", 0);
    if (!strcmp(name, "WindowId")) return sd_bus_message_append(m, "i", 0);
    return sd_bus_message_append(m, "s", !strcmp(name, "Category") ? "ApplicationStatus" : !strcmp(name, "Id") ? "meetily" : !strcmp(name, "Title") ? "Meetily" : !strcmp(name, "Status") ? "Active" : "");
}

static int on_click(sd_bus_message *m, void *data, sd_bus_error *e) {
    (void)e;
    if (strcmp(sd_bus_message_get_member(m), "Activate") == 0) tell(data, CLICKED);
    return sd_bus_reply_method_return(m, "");
}

static const sd_bus_vtable item_table[] = {
    SD_BUS_VTABLE_START(0),
    SD_BUS_PROPERTY("Category", "s", get_item, 0, 0),
    SD_BUS_PROPERTY("Id", "s", get_item, 0, 0),
    SD_BUS_PROPERTY("Title", "s", get_item, 0, 0),
    SD_BUS_PROPERTY("Status", "s", get_item, 0, 0),
    SD_BUS_PROPERTY("WindowId", "i", get_item, 0, 0),
    SD_BUS_PROPERTY("IconName", "s", get_item, 0, 0),
    SD_BUS_PROPERTY("IconPixmap", "a(iiay)", get_item, 0, 0),
    SD_BUS_PROPERTY("ToolTip", "(sa(iiay)ss)", get_item, 0, 0),
    SD_BUS_PROPERTY("ItemIsMenu", "b", get_item, 0, 0),
    SD_BUS_PROPERTY("Menu", "o", get_item, 0, 0),
    SD_BUS_METHOD("Activate", "ii", "", on_click, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_METHOD("SecondaryActivate", "ii", "", on_click, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_METHOD("ContextMenu", "ii", "", on_click, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_METHOD("Scroll", "is", "", on_click, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_SIGNAL("NewIcon", "", 0),
    SD_BUS_SIGNAL("NewToolTip", "", 0),
    SD_BUS_VTABLE_END,
};

static struct item *find(struct bus *b, int32_t id) {
    for (int i = 0; i < b->count; i++)
        if (b->items[i].id == id) return &b->items[i];
    return NULL;
}

/* The properties of one item, or of the menu itself when it is NULL. */
static int properties(sd_bus_message *m, const struct item *i) {
    if (!i) return sd_bus_message_append(m, "a{sv}", 1, "children-display", "s", "submenu");
    if (!i->label[0]) return sd_bus_message_append(m, "a{sv}", 1, "type", "s", "separator");
    /* An underscore would mark a key. */
    char label[2 * sizeof i->label];
    size_t n = 0;
    for (const char *c = i->label; *c; c++) {
        if (*c == '_') label[n++] = '_';
        label[n++] = *c;
    }
    label[n] = 0;
    return sd_bus_message_append(m, "a{sv}", 2, "label", "s", label, "enabled", "b", i->enabled);
}

static int reply_and_free(sd_bus_message *reply, int r) {
    if (r >= 0) r = sd_bus_send(NULL, reply, NULL);
    sd_bus_message_unref(reply);
    return r < 0 ? r : 1;
}

static int get_layout(sd_bus_message *m, void *data, sd_bus_error *e) {
    struct bus *b = data;
    int32_t parent, depth;
    int r = sd_bus_message_read(m, "ii", &parent, &depth);
    if (r < 0) return r;
    const struct item *one = find(b, parent);
    if (parent != 0 && !one) return sd_bus_error_set(e, SD_BUS_ERROR_INVALID_ARGS, "No such item");
    sd_bus_message *reply = NULL;
    if ((r = sd_bus_message_new_method_return(m, &reply)) < 0) return r;
    if (r >= 0) r = sd_bus_message_append(reply, "u", b->revision);
    if (r >= 0) r = sd_bus_message_open_container(reply, 'r', "ia{sv}av");
    if (r >= 0) r = sd_bus_message_append(reply, "i", parent);
    if (r >= 0) r = properties(reply, one);
    if (r >= 0) r = sd_bus_message_open_container(reply, 'a', "v");
    for (int i = 0; r >= 0 && parent == 0 && depth != 0 && i < b->count; i++) {
        r = sd_bus_message_open_container(reply, 'v', "(ia{sv}av)");
        if (r >= 0) r = sd_bus_message_open_container(reply, 'r', "ia{sv}av");
        if (r >= 0) r = sd_bus_message_append(reply, "i", b->items[i].id);
        if (r >= 0) r = properties(reply, &b->items[i]);
        if (r >= 0) r = sd_bus_message_append(reply, "av", 0);
        if (r >= 0) r = sd_bus_message_close_container(reply);
        if (r >= 0) r = sd_bus_message_close_container(reply);
    }
    if (r >= 0) r = sd_bus_message_close_container(reply);
    if (r >= 0) r = sd_bus_message_close_container(reply);
    return reply_and_free(reply, r);
}

static int get_group(sd_bus_message *m, void *data, sd_bus_error *e) {
    struct bus *b = data;
    const void *ids;
    size_t size;
    (void)e;
    int r = sd_bus_message_read_array(m, 'i', &ids, &size);
    if (r < 0) return r;
    sd_bus_message *reply = NULL;
    if ((r = sd_bus_message_new_method_return(m, &reply)) < 0) return r;
    if (r >= 0) r = sd_bus_message_open_container(reply, 'a', "(ia{sv})");
    for (int i = 0; r >= 0 && i < b->count; i++) {
        int asked = size == 0;
        for (size_t k = 0; k < size / 4; k++)
            if (((const int32_t *)ids)[k] == b->items[i].id) asked = 1;
        if (!asked) continue;
        r = sd_bus_message_open_container(reply, 'r', "ia{sv}");
        if (r >= 0) r = sd_bus_message_append(reply, "i", b->items[i].id);
        if (r >= 0) r = properties(reply, &b->items[i]);
        if (r >= 0) r = sd_bus_message_close_container(reply);
    }
    if (r >= 0) r = sd_bus_message_close_container(reply);
    return reply_and_free(reply, r);
}

static int get_one(sd_bus_message *m, void *data, sd_bus_error *e) {
    int32_t id;
    const char *name;
    int r = sd_bus_message_read(m, "is", &id, &name);
    if (r < 0) return r;
    const struct item *i = find(data, id);
    if (i && !strcmp(name, "label")) return sd_bus_reply_method_return(m, "v", "s", i->label);
    if (i && !strcmp(name, "enabled")) return sd_bus_reply_method_return(m, "v", "b", i->enabled);
    if (i && !strcmp(name, "visible")) return sd_bus_reply_method_return(m, "v", "b", 1);
    return sd_bus_error_set(e, SD_BUS_ERROR_INVALID_ARGS, "No such property");
}

static void chosen(struct bus *b, int32_t id, const char *type) {
    const struct item *i = find(b, id);
    if (i && i->enabled && i->label[0] && !strcmp(type, "clicked")) tell(b, id);
}

static int on_event(sd_bus_message *m, void *data, sd_bus_error *e) {
    int32_t id;
    const char *type;
    (void)e;
    int r = sd_bus_message_read(m, "is", &id, &type);
    if (r < 0) return r;
    chosen(data, id, type);
    return sd_bus_reply_method_return(m, "");
}

static int on_events(sd_bus_message *m, void *data, sd_bus_error *e) {
    (void)e;
    int r = sd_bus_message_enter_container(m, 'a', "(isvu)");
    while (r >= 0 && (r = sd_bus_message_enter_container(m, 'r', "isvu")) > 0) {
        int32_t id;
        const char *type;
        if ((r = sd_bus_message_read(m, "is", &id, &type)) < 0) return r;
        chosen(data, id, type);
        if ((r = sd_bus_message_skip(m, "vu")) < 0) return r;
        r = sd_bus_message_exit_container(m);
    }
    return r < 0 ? r : sd_bus_reply_method_return(m, "ai", 0);
}

static int about_to_show(sd_bus_message *m, void *data, sd_bus_error *e) {
    (void)data, (void)e;
    return sd_bus_reply_method_return(m, "b", 0);
}

static int about_to_show_group(sd_bus_message *m, void *data, sd_bus_error *e) {
    (void)data, (void)e;
    return sd_bus_reply_method_return(m, "aiai", 0, 0);
}

static int get_menu(sd_bus *bus, const char *path, const char *interface, const char *name, sd_bus_message *m, void *data, sd_bus_error *e) {
    (void)bus, (void)path, (void)interface, (void)data, (void)e;
    if (!strcmp(name, "Version")) return sd_bus_message_append(m, "u", 3);
    if (!strcmp(name, "IconThemePath")) return sd_bus_message_append(m, "as", 0);
    return sd_bus_message_append(m, "s", !strcmp(name, "TextDirection") ? "ltr" : "normal");
}

static const sd_bus_vtable menu_table[] = {
    SD_BUS_VTABLE_START(0),
    SD_BUS_PROPERTY("Version", "u", get_menu, 0, 0),
    SD_BUS_PROPERTY("TextDirection", "s", get_menu, 0, 0),
    SD_BUS_PROPERTY("Status", "s", get_menu, 0, 0),
    SD_BUS_PROPERTY("IconThemePath", "as", get_menu, 0, 0),
    SD_BUS_METHOD("GetLayout", "iias", "u(ia{sv}av)", get_layout, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_METHOD("GetGroupProperties", "aias", "a(ia{sv})", get_group, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_METHOD("GetProperty", "is", "v", get_one, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_METHOD("Event", "isvu", "", on_event, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_METHOD("EventGroup", "a(isvu)", "ai", on_events, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_METHOD("AboutToShow", "i", "b", about_to_show, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_METHOD("AboutToShowGroup", "ai", "aiai", about_to_show_group, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_SIGNAL("LayoutUpdated", "ui", 0),
    SD_BUS_SIGNAL("ItemsPropertiesUpdated", "a(ia{sv})a(ias)", 0),
    SD_BUS_VTABLE_END,
};

static int on_registered(sd_bus_message *m, void *data, sd_bus_error *e) {
    struct bus *b = data;
    (void)e;
    if (!sd_bus_message_is_method_error(m, NULL)) return 0;
    b->tray = 0;
    tell(b, CHANGED);
    return 0;
}

/* Whether some panel shows the icons that the watcher knows. */
static int on_host(sd_bus_message *m, void *data, sd_bus_error *e) {
    struct bus *b = data;
    int shown = 0;
    (void)e;
    if (sd_bus_message_is_method_error(m, NULL) || sd_bus_message_read(m, "v", "b", &shown) < 0) shown = 0;
    if (b->tray != shown) {
        b->tray = shown;
        tell(b, CHANGED);
    }
    return 0;
}

static void ask_host(struct bus *b) {
    sd_bus_call_method_async(b->bus, NULL, WATCHER, "/StatusNotifierWatcher", "org.freedesktop.DBus.Properties", "Get", on_host, b, "ss", WATCHER, "IsStatusNotifierHostRegistered");
}

static void enter_tray(struct bus *b) {
    sd_bus_call_method_async(b->bus, NULL, WATCHER, "/StatusNotifierWatcher", WATCHER, "RegisterStatusNotifierItem", on_registered, b, "s", b->name);
    ask_host(b);
}

/* The tray came or went, for example with a restart of the panel. */
static int on_watcher(sd_bus_message *m, void *data, sd_bus_error *e) {
    struct bus *b = data;
    const char *name, *old, *new;
    (void)e;
    if (sd_bus_message_read(m, "sss", &name, &old, &new) < 0) return 0;
    if (new[0]) enter_tray(b);
    else if (b->tray) {
        b->tray = 0;
        tell(b, CHANGED);
    }
    return 0;
}

static int on_host_change(sd_bus_message *m, void *data, sd_bus_error *e) {
    (void)m, (void)e;
    ask_host(data);
    return 0;
}

static void set_dark(struct bus *b, sd_bus_message *m) {
    uint32_t scheme;
    const char *inside;
    /* `Read` wraps the value twice. */
    while (sd_bus_message_peek_type(m, NULL, &inside) > 0 && !strcmp(inside, "v"))
        if (sd_bus_message_enter_container(m, 'v', "v") < 0) return;
    if (sd_bus_message_read(m, "v", "u", &scheme) < 0) return;
    int dark = scheme == 1;
    if (b->dark == dark) return;
    b->dark = dark;
    tell(b, CHANGED);
}

static int on_scheme(sd_bus_message *m, void *data, sd_bus_error *e) {
    (void)e;
    if (!sd_bus_message_is_method_error(m, NULL)) set_dark(data, m);
    return 0;
}

static int on_setting(sd_bus_message *m, void *data, sd_bus_error *e) {
    const char *group, *name;
    (void)e;
    if (sd_bus_message_read(m, "ss", &group, &name) < 0) return 0;
    if (!strcmp(group, "org.freedesktop.appearance") && !strcmp(name, "color-scheme")) set_dark(data, m);
    return 0;
}

static int on_note(sd_bus_message *m, void *data, sd_bus_error *e) {
    struct bus *b = data;
    (void)e;
    if (!sd_bus_message_is_method_error(m, NULL)) sd_bus_message_read(m, "u", &b->note);
    return 0;
}

void meetily_desktop_close(uint64_t handle) {
    struct bus *b = from(handle);
    sd_bus_flush_close_unref(b->bus);
    free(b);
}

/* The name on the bus of the app with the data that `name` stands for. */
static void own_name(char *to, size_t size, const uint8_t *name, size_t length) {
    uint64_t hash = 14695981039346656037u;
    for (size_t i = 0; i < length; i++) hash = (hash ^ name[i]) * 1099511628211u;
    snprintf(to, size, "com.meetily.Blood.d%016llx", (unsigned long long)hash);
}

/* Returns 0 when there is no desktop to talk to, and `RUNNING` when the app runs already with the
 * data that `name` stands for. That one comes to the front then. */
uint64_t meetily_desktop_open(const uint8_t *name, size_t size) {
    struct bus *b = calloc(1, sizeof *b);
    if (!b) return 0;
    b->dark = -1;
    if (sd_bus_open_user(&b->bus) < 0) {
        free(b);
        return 0;
    }
    snprintf(b->name, sizeof b->name, ITEM "-%d-1", (int)getpid());
    char own[64];
    own_name(own, sizeof own, name, size);
    int r = sd_bus_add_object_vtable(b->bus, NULL, ITEM_PATH, ITEM, item_table, b);
    if (r >= 0) r = sd_bus_add_object_vtable(b->bus, NULL, MENU_PATH, MENU, menu_table, b);
    if (r >= 0 && sd_bus_request_name(b->bus, own, 0) == -EEXIST) {
        sd_bus_call_method(b->bus, own, ITEM_PATH, ITEM, "Activate", NULL, NULL, "ii", 0, 0);
        meetily_desktop_close((uint64_t)(uintptr_t)b);
        return RUNNING;
    }
    if (r >= 0) r = sd_bus_request_name(b->bus, b->name, 0);
    if (r < 0) {
        meetily_desktop_close((uint64_t)(uintptr_t)b);
        return 0;
    }
    sd_bus_add_match_async(b->bus, NULL, "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='" WATCHER "'", on_watcher, NULL, b);
    sd_bus_add_match_async(b->bus, NULL, "type='signal',interface='" WATCHER "',member='StatusNotifierHostRegistered'", on_host_change, NULL, b);
    sd_bus_add_match_async(b->bus, NULL, "type='signal',interface='" WATCHER "',member='StatusNotifierHostUnregistered'", on_host_change, NULL, b);
    sd_bus_add_match_async(b->bus, NULL, "type='signal',interface='" SETTINGS "',member='SettingChanged'", on_setting, NULL, b);
    enter_tray(b);
    sd_bus_call_method_async(b->bus, NULL, PORTAL, "/org/freedesktop/portal/desktop", SETTINGS, "Read", on_scheme, b, "ss", "org.freedesktop.appearance", "color-scheme");
    sd_bus_flush(b->bus);
    return (uint64_t)(uintptr_t)b;
}

/* Handles what has arrived. Returns the next event, or 0 when there is none. */
int32_t meetily_desktop_next(uint64_t handle) {
    struct bus *b = from(handle);
    while (b->waiting < MOST_EVENTS && sd_bus_process(b->bus, NULL) > 0) {}
    if (b->tray && sd_bus_is_open(b->bus) <= 0) {
        b->tray = 0;
        tell(b, CHANGED);
    }
    sd_bus_flush(b->bus);
    if (b->waiting == 0) return 0;
    int32_t event = b->events[0];
    memmove(b->events, b->events + 1, sizeof b->events[0] * (size_t)--b->waiting);
    return event;
}

int32_t meetily_desktop_dark(uint64_t handle) { return from(handle)->dark; }

int32_t meetily_desktop_tray(uint64_t handle) { return from(handle)->tray; }

/* Replaces the menu. Each line has an id, `+` or `-` for whether it can be chosen, and a label. */
void meetily_desktop_menu(uint64_t handle, const uint8_t *text, size_t size, int32_t recording) {
    struct bus *b = from(handle);
    const char *at = (const char *)text, *end = at + size;
    b->count = 0;
    while (at < end && b->count < MOST_ITEMS) {
        struct item *i = &b->items[b->count];
        const char *stop = memchr(at, '\n', (size_t)(end - at));
        if (!stop) break;
        i->id = 0;
        while (at < stop && *at >= '0' && *at <= '9') i->id = i->id * 10 + (*at++ - '0');
        i->enabled = at < stop && *at == '+';
        if (at < stop) at++;
        size_t length = (size_t)(stop - at);
        if (length >= sizeof i->label) length = sizeof i->label - 1;
        memcpy(i->label, at, length);
        i->label[length] = 0;
        b->count++;
        at = stop + 1;
    }
    b->revision++;
    sd_bus_emit_signal(b->bus, MENU_PATH, MENU, "LayoutUpdated", "ui", b->revision, 0);
    if (b->recording != recording) {
        b->recording = recording;
        sd_bus_emit_signal(b->bus, ITEM_PATH, ITEM, "NewIcon", "");
        sd_bus_emit_signal(b->bus, ITEM_PATH, ITEM, "NewToolTip", "");
    }
    sd_bus_flush(b->bus);
}

/* The body may be read as markup, so what looks like it is escaped. */
void meetily_desktop_notify(uint64_t handle, const uint8_t *title, size_t title_size, const uint8_t *body, size_t body_size) {
    struct bus *b = from(handle);
    char head[256], text[2048];
    if (title_size >= sizeof head) return;
    memcpy(head, title, title_size);
    head[title_size] = 0;
    size_t n = 0;
    for (size_t i = 0; i < body_size && n + 6 < sizeof text; i++) {
        const char *safe = body[i] == '&' ? "&amp;" : body[i] == '<' ? "&lt;" : body[i] == '>' ? "&gt;" : NULL;
        if (safe) {
            memcpy(text + n, safe, strlen(safe));
            n += strlen(safe);
        } else text[n++] = (char)body[i];
    }
    text[n] = 0;
    sd_bus_call_method_async(b->bus, NULL, "org.freedesktop.Notifications", "/org/freedesktop/Notifications", "org.freedesktop.Notifications", "Notify", on_note, b,
                             "susssasa{sv}i", "Meetily", b->note, "", head, text, 0, 1, "desktop-entry", "s", "meetily", -1);
    sd_bus_flush(b->bus);
}

/* How much memory the computer has in KB, or 0 when it doesn't say. */
uint64_t meetily_desktop_memory(void) {
    long pages = sysconf(_SC_PHYS_PAGES), size = sysconf(_SC_PAGESIZE);
    return pages > 0 && size > 0 ? (uint64_t)pages * (uint64_t)size / 1024 : 0;
}

/* The engine for graphics cards is only used on Windows. */
uint64_t meetily_desktop_graphics(void) { return 0; }

uint64_t meetily_desktop_bind(uint64_t handle, const uint8_t *name, size_t size) {
    (void)handle, (void)name, (void)size;
    return 0;
}

void meetily_desktop_stay(uint64_t handle) { (void)handle; }

/* Only macOS has these settings. */
int32_t meetily_desktop_privacy(const uint8_t *pane, size_t size) {
    (void)pane, (void)size;
    return 0;
}

/* Prints the folder that the user picks. `$1` is the title. */
static const char chooser[] =
    "if command -v kdialog >/dev/null && { [ \"$XDG_CURRENT_DESKTOP\" = KDE ] || ! command -v zenity >/dev/null; }; then\n"
    "    exec kdialog --title \"$1\" --getexistingdirectory \"$HOME\"\n"
    "fi\n"
    "command -v zenity >/dev/null || exit 127\n"
    "exec zenity --file-selection --directory --title=\"$1\"\n";

static _Atomic pid_t folder_child;
static _Atomic int folder_closing;

/* Lets the user pick a folder. Writes its path into `out` and returns how long it is, 0 when they
 * change their mind, or -1 when it doesn't work. */
int64_t meetily_desktop_folder(const uint8_t *title, size_t title_size, uint8_t *out, size_t room) {
    if (atomic_load(&folder_closing)) return 0;
    char caption[256];
    size_t length = title_size < sizeof caption ? title_size : sizeof caption - 1;
    memcpy(caption, title, length);
    caption[length] = 0;
    int ends[2];
    if (pipe2(ends, O_CLOEXEC) != 0) return -1;
    pid_t child = fork();
    if (child == 0) {
        setpgid(0, 0);
        dup2(ends[1], STDOUT_FILENO);
        execl("/bin/sh", "sh", "-c", chooser, "sh", caption, (char *)NULL);
        _exit(127);
    }
    close(ends[1]);
    if (child > 0) {
        atomic_store(&folder_child, child);
        if (atomic_load(&folder_closing)) kill(-child, SIGTERM);
    }
    size_t size = 0;
    ssize_t got = child < 0 ? 0 : 1;
    while (got != 0 && size < room) {
        got = read(ends[0], out + size, room - size);
        if (got > 0) size += (size_t)got;
        else if (got < 0 && errno != EINTR) break;
    }
    close(ends[0]);
    int status = 0;
    if (child < 0) return -1;
    while (waitpid(child, &status, 0) < 0)
        if (errno != EINTR) {
            atomic_store(&folder_child, 0);
            return -1;
        }
    atomic_store(&folder_child, 0);
    if (atomic_load(&folder_closing)) return 0;
    if (!WIFEXITED(status) || WEXITSTATUS(status) > 1 || size == room) return -1;
    if (WEXITSTATUS(status) == 1) return 0;
    if (size > 0 && out[size - 1] == '\n') size--;
    return (int64_t)size;
}

void meetily_desktop_dismiss_folder(void) {
    atomic_store(&folder_closing, 1);
    pid_t child = atomic_load(&folder_child);
    if (child > 0) kill(-child, SIGTERM);
}
