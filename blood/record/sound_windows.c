/* Records through WASAPI, for `sound.blood`: microphones, and what speakers play. One connection
 * belongs to one thread, and no call waits for sound. */
#define COBJMACROS
#define INITGUID
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <mmdeviceapi.h>
#include <audioclient.h>
#include <functiondiscoverykeys_devpkey.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

/* No library that C can link has these. */
const GUID IID_IMMNotificationClient = {0x7991eec9, 0x7e89, 0x4d85, {0x83, 0x90, 0x6c, 0x70, 0x3c, 0xec, 0x60, 0xc0}};
const GUID IID_IMMEndpoint = {0x1be09788, 0x6894, 0x4089, {0x85, 0x86, 0x9a, 0x2a, 0x6c, 0x26, 0x5a, 0xc5}};
const GUID IID_IMMDeviceEnumerator = {0xa95664d2, 0x9614, 0x4f35, {0xa7, 0x46, 0xde, 0x8d, 0xb6, 0x36, 0x17, 0xe6}};
const GUID CLSID_MMDeviceEnumerator = {0xbcde0395, 0xe52f, 0x467c, {0x8e, 0x3d, 0xc4, 0x57, 0x92, 0x91, 0x69, 0x2e}};
const GUID IID_IAudioClient = {0x1cb9ad4c, 0xdbfa, 0x4c32, {0xb1, 0x78, 0xc2, 0xf5, 0x68, 0xa7, 0x03, 0xb2}};
const GUID IID_IAudioCaptureClient = {0xc8adbd64, 0xe71e, 0x48a0, {0xa4, 0xde, 0x18, 0x5c, 0x39, 0x5c, 0xd3, 0x17}};

#define RATE 48000
#define MS UINT64_C(1000000)
/* Packets this close to where they should be belong right after each other. */
#define SLACK_NS ((int64_t)(20 * MS))
/* A hole longer than this is the computer sleeping, not a pause in the sound. */
#define SLEPT_NS ((int64_t)(10000 * MS))

struct connection {
    IMMNotificationClient changes; /* first, so that the callbacks find the rest */
    IMMDeviceEnumerator *devices;
    int watching;
    volatile LONG changed;
    IAudioClient *client;
    IAudioCaptureClient *capture;
    int plays; /* records what a speaker plays, which delivers nothing while nothing plays */
    int gone;
    uint32_t channels;
    float *waiting; /* samples that have arrived and not been read */
    size_t have, at, room;
    uint64_t consumed; /* frames handed out since the stream started */
    uint64_t start_ns; /* time of the first sample, on the clock that Blood uses */
    uint64_t next_ns;  /* when the next sample is due */
};

static uint64_t now_ns(void) {
    LARGE_INTEGER count, rate;
    QueryPerformanceCounter(&count);
    QueryPerformanceFrequency(&rate);
    uint64_t c = (uint64_t)count.QuadPart, r = (uint64_t)rate.QuadPart;
    return c / r * 1000000000u + c % r * 1000000000u / r;
}

static struct connection *from(uint64_t handle) { return (struct connection *)(uintptr_t)handle; }
static uint64_t length_ns(uint64_t frames) { return frames * MS / (RATE / 1000); }
static size_t frames_in(int64_t ns) { return (size_t)((uint64_t)ns / 1000 * (RATE / 1000) / 1000); }

/* Being told about devices. The connection outlives this, so it isn't counted. */
static HRESULT STDMETHODCALLTYPE ask(IMMNotificationClient *me, REFIID id, void **out) {
    if (!IsEqualIID(id, &IID_IUnknown) && !IsEqualIID(id, &IID_IMMNotificationClient)) {
        *out = NULL;
        return E_NOINTERFACE;
    }
    *out = me;
    return S_OK;
}
static ULONG STDMETHODCALLTYPE hold(IMMNotificationClient *me) { return (void)me, 1; }
static HRESULT mark(IMMNotificationClient *me) {
    InterlockedExchange(&((struct connection *)me)->changed, 1);
    return S_OK;
}
static HRESULT STDMETHODCALLTYPE on_state(IMMNotificationClient *me, LPCWSTR id, DWORD state) { return (void)id, (void)state, mark(me); }
static HRESULT STDMETHODCALLTYPE on_device(IMMNotificationClient *me, LPCWSTR id) { return (void)id, mark(me); }
static HRESULT STDMETHODCALLTYPE on_default(IMMNotificationClient *me, EDataFlow flow, ERole role, LPCWSTR id) { return (void)flow, (void)role, (void)id, mark(me); }
static HRESULT STDMETHODCALLTYPE on_property(IMMNotificationClient *me, LPCWSTR id, const PROPERTYKEY key) { return (void)me, (void)id, (void)key, S_OK; }
static IMMNotificationClientVtbl told = {ask, hold, hold, on_state, on_device, on_device, on_default, on_property};

void meetily_sound_close(uint64_t handle) {
    struct connection *c = from(handle);
    if (c->client) IAudioClient_Stop(c->client);
    if (c->capture) IAudioCaptureClient_Release(c->capture);
    if (c->client) IAudioClient_Release(c->client);
    if (c->watching) IMMDeviceEnumerator_UnregisterEndpointNotificationCallback(c->devices, &c->changes);
    if (c->devices) IMMDeviceEnumerator_Release(c->devices);
    free(c->waiting);
    free(c);
    CoUninitialize();
}

/* Returns 0 when Windows has no sound service. */
uint64_t meetily_sound_connect(void) {
    if (FAILED(CoInitializeEx(NULL, COINIT_MULTITHREADED))) return 0;
    struct connection *c = calloc(1, sizeof *c);
    if (!c) {
        CoUninitialize();
        return 0;
    }
    c->changes.lpVtbl = &told;
    if (SUCCEEDED(CoCreateInstance(&CLSID_MMDeviceEnumerator, NULL, CLSCTX_ALL, &IID_IMMDeviceEnumerator, (void **)&c->devices))) return (uint64_t)(uintptr_t)c;
    c->devices = NULL;
    meetily_sound_close((uint64_t)(uintptr_t)c);
    return 0;
}

/* Asks to hear about devices that come, go, or become the default. */
void meetily_sound_watch(uint64_t handle) {
    struct connection *c = from(handle);
    c->watching = SUCCEEDED(IMMDeviceEnumerator_RegisterEndpointNotificationCallback(c->devices, &c->changes));
}

/* Whether anything has changed since the last call. */
int32_t meetily_sound_changed(uint64_t handle) { return InterlockedExchange(&from(handle)->changed, 0) != 0; }

/* Writes text as UTF-8 if all of it fits. A name cut short would name another device. */
static int copy(char *to, size_t size, const wchar_t *text) {
    return text && *text && WideCharToMultiByte(CP_UTF8, 0, text, -1, to, (int)size, NULL, NULL) > 1;
}

/* What Windows calls a device, and what people call it. */
static int describe(IMMDevice *device, char *name, size_t name_size, char *label, size_t label_size) {
    LPWSTR id = NULL;
    IPropertyStore *store = NULL;
    PROPVARIANT value;
    PropVariantInit(&value);
    int ok = SUCCEEDED(IMMDevice_GetId(device, &id)) && copy(name, name_size, id) &&
             SUCCEEDED(IMMDevice_OpenPropertyStore(device, STGM_READ, &store)) &&
             SUCCEEDED(IPropertyStore_GetValue(store, &PKEY_Device_FriendlyName, &value)) && value.vt == VT_LPWSTR &&
             copy(label, label_size, value.pwszVal);
    PropVariantClear(&value);
    if (store) IPropertyStore_Release(store);
    CoTaskMemFree(id);
    return ok;
}

/* Finds the default microphone, or the default speakers when `system` is set, and what to call it.
 * Returns 1 when there is one, 0 when there is none, -1 on failure. */
int32_t meetily_sound_default(uint64_t handle, int32_t system, uint8_t *name, size_t name_size, uint8_t *label, size_t label_size) {
    IMMDevice *device = NULL;
    HRESULT r = IMMDeviceEnumerator_GetDefaultAudioEndpoint(from(handle)->devices, system ? eRender : eCapture, eConsole, &device);
    if (r == E_NOTFOUND) return 0;
    if (FAILED(r)) return -1;
    int ok = describe(device, (char *)name, name_size, (char *)label, label_size);
    IMMDevice_Release(device);
    return ok;
}

/* Lists every microphone, or every speaker, as `name<TAB>label<NEWLINE>`. Returns how many bytes it
 * wrote, or -1 on failure. */
int64_t meetily_sound_devices(uint64_t handle, int32_t system, uint8_t *text, size_t size) {
    IMMDeviceCollection *all = NULL;
    UINT count = 0;
    size_t used = 0;
    if (FAILED(IMMDeviceEnumerator_EnumAudioEndpoints(from(handle)->devices, system ? eRender : eCapture, DEVICE_STATE_ACTIVE, &all))) return -1;
    IMMDeviceCollection_GetCount(all, &count);
    for (UINT i = 0; i < count; i++) {
        IMMDevice *device = NULL;
        char name[512], label[512];
        if (FAILED(IMMDeviceCollection_Item(all, i, &device))) continue;
        int ok = describe(device, name, sizeof name, label, sizeof label);
        IMMDevice_Release(device);
        size_t n = ok ? strlen(name) : 0, d = ok ? strlen(label) : 0;
        if (!ok || n + d + 2 > size - used || strpbrk(name, "\t\n")) continue;
        for (size_t k = 0; k < d; k++)
            if (label[k] == '\n') label[k] = ' ';
        memcpy(text + used, name, n);
        text[used + n] = '\t';
        memcpy(text + used + n + 1, label, d);
        text[used + n + 1 + d] = '\n';
        used += n + d + 2;
    }
    IMMDeviceCollection_Release(all);
    return (int64_t)used;
}

/* Finds a device by the name that `describe` gave it, or NULL. */
static IMMDevice *find(struct connection *c, const uint8_t *source, size_t source_size) {
    wchar_t id[512];
    IMMDevice *device = NULL;
    int n = MultiByteToWideChar(CP_UTF8, 0, (const char *)source, (int)source_size, id, 511);
    if (n <= 0) return NULL;
    id[n] = 0;
    return SUCCEEDED(IMMDeviceEnumerator_GetDevice(c->devices, id, &device)) ? device : NULL;
}

/* Whether a device is connected over Bluetooth, or -1 when Windows doesn't say. */
int32_t meetily_sound_bluetooth(uint64_t handle, const uint8_t *source, size_t source_size) {
    IMMDevice *device = find(from(handle), source, source_size);
    IPropertyStore *store = NULL;
    PROPVARIANT value;
    int32_t answer = -1;
    if (!device) return -1;
    PropVariantInit(&value);
    /* The driver that found it: BTHENUM, BTHHFENUM, HDAUDIO, USB, or ROOT for one made of software. */
    if (SUCCEEDED(IMMDevice_OpenPropertyStore(device, STGM_READ, &store)) &&
        SUCCEEDED(IPropertyStore_GetValue(store, &PKEY_Device_EnumeratorName, &value)) && value.vt == VT_LPWSTR && value.pwszVal) {
        if (_wcsnicmp(value.pwszVal, L"BTH", 3) == 0) answer = 1;
        else if (_wcsicmp(value.pwszVal, L"HDAUDIO") == 0 || _wcsicmp(value.pwszVal, L"USB") == 0) answer = 0;
    }
    PropVariantClear(&value);
    if (store) IPropertyStore_Release(store);
    IMMDevice_Release(device);
    return answer;
}

/* Desktop programs don't have to ask on Windows. */
int32_t meetily_sound_mic_permission(void) { return 1; }
int32_t meetily_sound_request_mic_permission(void) { return 1; }
int32_t meetily_sound_system_audio_permission(void) { return 1; }

/* Starts recording 32-bit float at 48 kHz. Windows converts from whatever the device uses, and
 * keeps up to a second for a thread that is busy. Returns 0 on failure. */
int32_t meetily_sound_record(uint64_t handle, const uint8_t *source, size_t source_size, uint32_t channels, int32_t chosen) {
    (void)chosen;
    struct connection *c = from(handle);
    IMMDevice *device = find(c, source, source_size);
    IMMEndpoint *end = NULL;
    EDataFlow flow = eCapture;
    if (!device) return 0;
    int ok = SUCCEEDED(IMMDevice_QueryInterface(device, &IID_IMMEndpoint, (void **)&end)) && SUCCEEDED(IMMEndpoint_GetDataFlow(end, &flow)) &&
             SUCCEEDED(IMMDevice_Activate(device, &IID_IAudioClient, CLSCTX_ALL, NULL, (void **)&c->client));
    if (end) IMMEndpoint_Release(end);
    IMMDevice_Release(device);
    if (!ok) return 0;
    c->plays = flow == eRender;
    c->channels = channels;
    WAVEFORMATEX format = {3 /* float */, (WORD)channels, RATE, RATE * channels * 4, (WORD)(channels * 4), 32, 0};
    DWORD flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY | (c->plays ? AUDCLNT_STREAMFLAGS_LOOPBACK : 0);
    if (FAILED(IAudioClient_Initialize(c->client, AUDCLNT_SHAREMODE_SHARED, flags, 10000000, 0, &format, NULL))) return 0;
    if (FAILED(IAudioClient_GetService(c->client, &IID_IAudioCaptureClient, (void **)&c->capture))) return 0;
    if (FAILED(IAudioClient_Start(c->client))) return 0;
    if (c->plays) c->start_ns = c->next_ns = now_ns();
    return 1;
}

/* Adds samples to those waiting, or silence when there are none. */
static int push(struct connection *c, const float *samples, size_t frames) {
    size_t count = frames * c->channels;
    if (c->at > 0) {
        memmove(c->waiting, c->waiting + c->at, (c->have - c->at) * sizeof(float));
        c->have -= c->at;
        c->at = 0;
    }
    if (c->have + count > c->room) {
        size_t room = (c->have + count) * 2;
        float *more = realloc(c->waiting, room * sizeof(float));
        if (!more) return 0;
        c->waiting = more;
        c->room = room;
    }
    if (samples) memcpy(c->waiting + c->have, samples, count * sizeof(float));
    else memset(c->waiting + c->have, 0, count * sizeof(float));
    c->have += count;
    return 1;
}

/* Takes what has arrived, with silence where a speaker had nothing to play or sound was lost. */
static int arrive(struct connection *c) {
    for (UINT32 size = 0;;) {
        BYTE *data;
        UINT32 frames;
        DWORD flags;
        UINT64 position, time;
        if (FAILED(IAudioCaptureClient_GetNextPacketSize(c->capture, &size))) return 0;
        if (size == 0) break;
        HRESULT r = IAudioCaptureClient_GetBuffer(c->capture, &data, &frames, &flags, &position, &time);
        if (FAILED(r)) return 0;
        if (r == AUDCLNT_S_BUFFER_EMPTY) break;
        uint64_t at = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR ? now_ns() - length_ns(frames) : time * 100;
        if (!c->start_ns) c->start_ns = c->next_ns = at;
        int64_t gap = (int64_t)(at - c->next_ns);
        size_t skip = 0;
        int ok = 1;
        if (gap > SLACK_NS && gap < SLEPT_NS && (c->plays || flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY)) ok = push(c, NULL, frames_in(gap));
        /* Silence has already taken the place of the beginning. */
        if (gap < -SLACK_NS && c->plays) skip = min(frames_in(-gap), frames);
        if (ok) ok = push(c, flags & AUDCLNT_BUFFERFLAGS_SILENT ? NULL : (const float *)data + skip * c->channels, frames - skip);
        IAudioCaptureClient_ReleaseBuffer(c->capture, frames);
        if (!ok) return 0;
        c->next_ns = at + length_ns(frames);
    }
    if (!c->plays) return 1;
    /* Leaves room for a packet that is on its way. */
    int64_t quiet = (int64_t)(now_ns() - 50 * MS - c->next_ns);
    if (quiet < (int64_t)(50 * MS)) return 1;
    if (quiet >= SLEPT_NS) {
        c->next_ns += (uint64_t)quiet;
        return 1;
    }
    size_t frames = frames_in(quiet);
    c->next_ns += length_ns(frames);
    return push(c, NULL, frames);
}

/* Copies what has arrived. Sets when the stream's first sample was captured, and the number of the
 * first frame copied, counted from there. Returns how many samples it copied, 0 when none are
 * waiting, or -1 when the device is gone. */
int64_t meetily_sound_read(uint64_t handle, float *out, size_t size, uint64_t *start_ns, uint64_t *first_frame) {
    struct connection *c = from(handle);
    if (!c->gone && !arrive(c)) c->gone = 1;
    size_t take = min(c->have - c->at, size - size % c->channels);
    *start_ns = c->start_ns;
    *first_frame = c->consumed;
    if (take == 0) return c->gone ? -1 : 0;
    memcpy(out, c->waiting + c->at, take * sizeof(float));
    c->at += take;
    c->consumed += take / c->channels;
    return (int64_t)take;
}

/* Only macOS keeps sound from the app without an error. */
int32_t meetily_sound_refused(uint64_t handle, int32_t system) {
    (void)handle, (void)system;
    return 0;
}
