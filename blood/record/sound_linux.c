/* Records from PulseAudio, or from PipeWire through its PulseAudio service, for `sound.blood`.
 * One connection belongs to one thread. Nothing here waits longer than WAIT_MS. */
#include <pulse/pulseaudio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define RATE 48000
#define WAIT_MS 5000

struct connection {
    pa_mainloop *loop;
    pa_context *context;
    pa_stream *stream;
    int changed; /* devices came, went or changed since `changed` was last asked */
    size_t used;       /* bytes already taken from the fragment at the front */
    uint64_t consumed; /* bytes handed out since the stream started */
    uint64_t start_ns; /* monotonic time of the first sample */
};

struct reply {
    char *name;
    size_t name_size;
    char *label;
    size_t label_size;
    int done;
    int found;
};

static uint64_t now_ns(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (uint64_t)t.tv_sec * 1000000000u + (uint64_t)t.tv_nsec;
}

static struct connection *from(uint64_t handle) { return (struct connection *)(uintptr_t)handle; }

static int alive(struct connection *c) { return PA_CONTEXT_IS_GOOD(pa_context_get_state(c->context)); }

/* Handles events, waiting up to 10 ms for the first. Returns 0 when the connection is gone. */
static int turn(struct connection *c) {
    return pa_mainloop_prepare(c->loop, 10000) >= 0 && pa_mainloop_poll(c->loop) >= 0 &&
           pa_mainloop_dispatch(c->loop) >= 0 && alive(c);
}

/* Waits for a request to finish and releases it. */
static int finished(struct connection *c, pa_operation *op, uint64_t wait_ms) {
    uint64_t deadline = now_ns() + wait_ms * 1000000u;
    if (!op) return 0;
    while (pa_operation_get_state(op) == PA_OPERATION_RUNNING && now_ns() < deadline && turn(c)) {}
    int ok = pa_operation_get_state(op) == PA_OPERATION_DONE;
    if (!ok) pa_operation_cancel(op);
    pa_operation_unref(op);
    return ok;
}

void meetily_sound_close(uint64_t handle) {
    struct connection *c = from(handle);
    if (c->stream) {
        pa_stream_disconnect(c->stream);
        pa_stream_unref(c->stream);
    }
    if (c->context) {
        pa_context_disconnect(c->context);
        pa_context_unref(c->context);
    }
    if (c->loop) pa_mainloop_free(c->loop);
    free(c);
}

/* Returns 0 when no server answers. */
uint64_t meetily_sound_connect(void) {
    struct connection *c = calloc(1, sizeof *c);
    if (!c) return 0;
    c->loop = pa_mainloop_new();
    if (c->loop) c->context = pa_context_new(pa_mainloop_get_api(c->loop), "Meetily");
    if (c->context && pa_context_connect(c->context, NULL, PA_CONTEXT_NOAUTOSPAWN, NULL) >= 0) {
        uint64_t deadline = now_ns() + WAIT_MS * UINT64_C(1000000);
        while (pa_context_get_state(c->context) != PA_CONTEXT_READY && now_ns() < deadline && turn(c)) {}
        if (pa_context_get_state(c->context) == PA_CONTEXT_READY) return (uint64_t)(uintptr_t)c;
    }
    meetily_sound_close((uint64_t)(uintptr_t)c);
    return 0;
}

static void on_change(pa_context *context, pa_subscription_event_type_t type, uint32_t index, void *data) {
    (void)context, (void)type, (void)index;
    ((struct connection *)data)->changed = 1;
}

/* Asks to hear about devices that come, go, or become the default. */
void meetily_sound_watch(uint64_t handle) {
    struct connection *c = from(handle);
    pa_context_set_subscribe_callback(c->context, on_change, c);
    pa_operation *op = pa_context_subscribe(c->context, PA_SUBSCRIPTION_MASK_SERVER | PA_SUBSCRIPTION_MASK_SINK | PA_SUBSCRIPTION_MASK_SOURCE, NULL, NULL);
    if (op) pa_operation_unref(op);
}

/* Whether anything has changed since the last call. */
int32_t meetily_sound_changed(uint64_t handle) {
    struct connection *c = from(handle);
    for (int i = 0; i < 32 && pa_mainloop_iterate(c->loop, 0, NULL) > 0; i++) {}
    int changed = c->changed;
    c->changed = 0;
    return changed;
}

/* Copies text that fits. A name cut short would name another device. */
static int copy(char *to, size_t size, const char *text) {
    size_t length = text ? strlen(text) : 0;
    if (length == 0 || length >= size) return 0;
    memcpy(to, text, length + 1);
    return 1;
}

static void on_server(pa_context *context, const pa_server_info *info, void *data) {
    struct reply *r = data;
    (void)context;
    /* The caller asked for the sink when `found` starts at 1. */
    if (info) r->done = copy(r->name, r->name_size, r->found ? info->default_sink_name : info->default_source_name);
    r->found = 0;
}

static void on_sink(pa_context *context, const pa_sink_info *info, int last, void *data) {
    struct reply *r = data;
    (void)context;
    if (last || !info) return;
    r->found = copy(r->name, r->name_size, info->monitor_source_name) && copy(r->label, r->label_size, info->description);
}

static void on_source(pa_context *context, const pa_source_info *info, int last, void *data) {
    struct reply *r = data;
    (void)context;
    if (last || !info) return;
    /* Without a microphone the server offers a speaker's monitor as the default source. */
    r->found = info->monitor_of_sink == PA_INVALID_INDEX && copy(r->label, r->label_size, info->description);
}

/* Finds the source to record for the default microphone, or for the default speakers when `system`
 * is set, and what to call it. Returns 1 when there is one, 0 when there is none, -1 on failure. */
int32_t meetily_sound_default(uint64_t handle, int32_t system, uint8_t *name, size_t name_size, uint8_t *label, size_t label_size) {
    struct connection *c = from(handle);
    struct reply r = {(char *)name, name_size, (char *)label, label_size, 0, system};
    if (!finished(c, pa_context_get_server_info(c->context, on_server, &r), WAIT_MS)) return -1;
    if (!r.done) return 0;
    char asked[512];
    if (!copy(asked, sizeof asked, r.name)) return 0;
    pa_operation *op = system ? pa_context_get_sink_info_by_name(c->context, asked, on_sink, &r)
                              : pa_context_get_source_info_by_name(c->context, asked, on_source, &r);
    if (!finished(c, op, WAIT_MS)) return alive(c) ? 0 : -1;
    return r.found;
}

struct list { char *text; size_t size, used; };

/* Adds `name<TAB>label<NEWLINE>` if all of it fits. */
static void add(struct list *l, const char *name, const char *label) {
    size_t n = name ? strlen(name) : 0, d = label ? strlen(label) : 0;
    if (n == 0 || d == 0 || n >= 512 || d >= 512 || n + d + 2 > l->size - l->used || strpbrk(name, "\t\n")) return;
    memcpy(l->text + l->used, name, n);
    l->text[l->used + n] = '\t';
    char *to = l->text + l->used + n + 1;
    for (size_t i = 0; i < d; i++) to[i] = label[i] == '\n' ? ' ' : label[i];
    to[d] = '\n';
    l->used += n + d + 2;
}

static void list_sink(pa_context *context, const pa_sink_info *info, int last, void *data) {
    (void)context;
    if (!last && info) add(data, info->monitor_source_name, info->description);
}

static void list_source(pa_context *context, const pa_source_info *info, int last, void *data) {
    (void)context;
    if (!last && info && info->monitor_of_sink == PA_INVALID_INDEX) add(data, info->name, info->description);
}

/* Lists every microphone, or every speaker by the source that records it, a line each. Returns how
 * many bytes it wrote, or -1 on failure. */
int64_t meetily_sound_devices(uint64_t handle, int32_t system, uint8_t *text, size_t size) {
    struct connection *c = from(handle);
    struct list l = {(char *)text, size, 0};
    pa_operation *op = system ? pa_context_get_sink_info_list(c->context, list_sink, &l) : pa_context_get_source_info_list(c->context, list_source, &l);
    return finished(c, op, WAIT_MS) ? (int64_t)l.used : -1;
}

/* Whether a source belongs to a Bluetooth device, or -1 when its name doesn't say. PulseAudio calls them
 * `bluez_sink.*.monitor` and `bluez_source.*`, and PipeWire `bluez_output.*.monitor` and `bluez_input.*`. */
int32_t meetily_sound_bluetooth(uint64_t handle, const uint8_t *source, size_t source_size) {
    (void)handle;
    if (source_size >= 6 && memcmp(source, "bluez_", 6) == 0) return 1;
    return source_size >= 5 && memcmp(source, "alsa_", 5) == 0 ? 0 : -1;
}

/* The sound server doesn't ask on Linux. */
int32_t meetily_sound_mic_permission(void) { return 1; }
int32_t meetily_sound_request_mic_permission(void) { return 1; }
int32_t meetily_sound_system_audio_permission(void) { return 1; }

/* Starts recording 32-bit float at 48 kHz. The server converts from whatever the device uses, and
 * delivers every 50 ms. Without ADJUST_LATENCY it may hold back a second or more.
 * Returns 0 on failure. */
int32_t meetily_sound_record(uint64_t handle, const uint8_t *source, size_t source_size, uint32_t channels, int32_t chosen) {
    (void)chosen;
    struct connection *c = from(handle);
    pa_sample_spec spec = {PA_SAMPLE_FLOAT32NE, RATE, (uint8_t)channels};
    pa_buffer_attr buffer = {UINT32_MAX, UINT32_MAX, UINT32_MAX, UINT32_MAX, RATE / 20 * channels * 4};
    char name[512];
    if (source_size >= sizeof name) return 0;
    memcpy(name, source, source_size);
    name[source_size] = 0;
    c->stream = pa_stream_new(c->context, "Capture", &spec, NULL);
    if (!c->stream || pa_stream_connect_record(c->stream, name, &buffer, PA_STREAM_DONT_MOVE | PA_STREAM_ADJUST_LATENCY) < 0) return 0;
    uint64_t deadline = now_ns() + WAIT_MS * UINT64_C(1000000);
    while (pa_stream_get_state(c->stream) == PA_STREAM_CREATING && now_ns() < deadline && turn(c)) {}
    return pa_stream_get_state(c->stream) == PA_STREAM_READY;
}

/* Copies what has arrived. Sets when the stream's first sample was captured, and the number of the
 * first frame copied, counted from there. Returns how many samples it
 * copied, 0 when none are waiting, or -1 when the device or the server is gone. */
int64_t meetily_sound_read(uint64_t handle, float *out, size_t size, uint64_t *start_ns, uint64_t *first_frame) {
    struct connection *c = from(handle);
    size_t channels = pa_stream_get_sample_spec(c->stream)->channels, copied = 0;
    *first_frame = c->consumed / (channels * 4);
    /* Bounded, so a busy server cannot keep samples waiting. */
    for (int i = 0; i < 32 && pa_mainloop_iterate(c->loop, 0, NULL) > 0; i++) {}
    while (copied < size) {
        const void *data;
        size_t length;
        if (pa_stream_get_state(c->stream) != PA_STREAM_READY || pa_stream_peek(c->stream, &data, &length) < 0) break;
        if (length == 0) break;
        /* A device can be ready a second before it delivers, so time the sound and not the stream. */
        if (!c->start_ns) c->start_ns = now_ns() - length / (channels * 4) * UINT64_C(1000000) / (RATE / 1000);
        size_t take = length - c->used;
        if (take > (size - copied) * 4) take = (size - copied) * 4;
        /* A hole is audio the server lost. Silence keeps the rest in time. */
        if (data) memcpy(out + copied, (const char *)data + c->used, take);
        else memset(out + copied, 0, take);
        copied += take / 4;
        c->consumed += take;
        c->used += take;
        if (c->used < length) break;
        c->used = 0;
        pa_stream_drop(c->stream);
    }
    *start_ns = c->start_ns;
    if (copied > 0) return (int64_t)copied;
    return alive(c) && pa_stream_get_state(c->stream) == PA_STREAM_READY ? 0 : -1;
}

/* Only macOS keeps sound from the app without an error. */
int32_t meetily_sound_refused(uint64_t handle, int32_t system) {
    (void)handle, (void)system;
    return 0;
}
