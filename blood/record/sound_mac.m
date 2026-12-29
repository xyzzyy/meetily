/* Records through Core Audio, for `sound.blood`: microphones, and what speakers play through a
 * process tap (macOS 14.2 or later), as `core_audio.rs` in the Rust app does. Core Audio calls
 * `arrive` on a thread of its own, which only copies into a ring. `read` converts to 48 kHz on the
 * thread that asks, and no call waits for sound.
 *
 * For tests, MEETILY_TAP_ONLY=PID records only what that process plays, keeps it from the speakers,
 * and offers no microphone. `live_mac.sh` uses it, so that a test never hears the room or other apps. */
#import <AVFoundation/AVFoundation.h>
#import <AudioToolbox/AudioToolbox.h>
#import <CoreAudio/AudioHardwareTapping.h>
#import <CoreAudio/CATapDescription.h>
#import <CoreAudio/CoreAudio.h>
#import <Foundation/Foundation.h>
#include <mach/mach_time.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define RATE 48000
/* What a converter's input callback says when the ring is empty, which ends that conversion early. */
#define EMPTY 'empt'
/* A hole longer than this is the computer sleeping, not lost sound. */
#define SLEPT_SECONDS 10
/* How often a stream looks for what it isn't told about, and says what it lost. */
#define CHECK_NS 1000000000ull
#define REPORT_NS 10000000000ull
/* While another app plays, a tap that hears nothing at all for this long is probably not allowed to. */
#define DEAF_NS 8000000000ull
/* The aggregate devices of taps are this app's own, and nobody else sees them. */
#define TAP_PREFIX "meetily-tap-"

/* Holes that can wait to be read. When there are more, what comes next goes into the last one. */
#define HOLES 64

/* Frames that never came: `frames` of them before the frame that is number `at` in the ring. */
struct hole {
    uint64_t at, frames;
};

struct connection {
    uint64_t seen; /* the changes that `changed` has already told about */
    AudioObjectID device; /* what is recorded: a microphone, or the aggregate device of a tap */
    AudioObjectID tap;
    AudioObjectID watched; /* the device whose loss ends the recording */
    AudioDeviceIOProcID proc;
    int started;
    uint32_t channels; /* that `read` hands out */
    double rate;       /* of the device */
    uint64_t rates;    /* the changes when the rate was last looked at */
    double device_rate; /* of a tap's aggregate device, once it has run for a while */
    uint64_t opened_ns, checked_ns, reported_ns;
    /* Frames at the device's rate, written by `arrive` and read by `read`. */
    float *ring;
    size_t ring_frames;
    _Atomic uint64_t written, taken;
    /* Lost sound, which `read` hands out as silence a little at a time. `arrive` adds holes, and
     * `read` takes them. */
    struct hole holes[HOLES];
    _Atomic uint32_t holes_made, holes_filled;
    uint64_t owed;                 /* frames that `arrive` still has to make a hole for */
    uint64_t filled;               /* frames of the first hole that `read` has handed out */
    _Atomic uint64_t missed, full; /* frames that Core Audio lost, and that the ring had no room for */
    uint64_t reported;
    _Atomic uint64_t first_host; /* mach time of the first sample, or 0 */
    double next_sample; /* the device's sample time that `arrive` expects next */
    int timed;
    AudioConverterRef converter;
    float *staging; /* frames from the ring for the converter */
    size_t staging_frames;
    uint64_t consumed; /* 48 kHz frames handed out */
    int heard;         /* whether any sample wasn't zero */
    uint64_t deaf_ns;  /* since when another app plays and this hears nothing, or 0 */
};

static struct connection *from(uint64_t handle) { return (struct connection *)(uintptr_t)handle; }

static uint64_t host_ns(uint64_t host) {
    static mach_timebase_info_data_t base;
    if (base.denom == 0) mach_timebase_info(&base);
    return (uint64_t)((__uint128_t)host * base.numer / base.denom);
}

/* Changes to the devices are counted for the whole program, so that no listener outlives what it
 * writes to. */
static _Atomic uint64_t changes = 1;

static OSStatus on_change(AudioObjectID object, UInt32 count, const AudioObjectPropertyAddress *what, void *data) {
    (void)object, (void)count, (void)what, (void)data;
    atomic_fetch_add(&changes, 1);
    return noErr;
}

static void listen_once(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        const AudioObjectPropertySelector kinds[] = {kAudioHardwarePropertyDevices, kAudioHardwarePropertyDefaultInputDevice, kAudioHardwarePropertyDefaultOutputDevice};
        for (size_t i = 0; i < sizeof kinds / sizeof kinds[0]; i++) {
            AudioObjectPropertyAddress a = {kinds[i], kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
            AudioObjectAddPropertyListener(kAudioObjectSystemObject, &a, on_change, NULL);
        }
    });
}

static OSStatus get(AudioObjectID object, AudioObjectPropertySelector selector, AudioObjectPropertyScope scope, UInt32 size, void *out) {
    AudioObjectPropertyAddress a = {selector, scope, kAudioObjectPropertyElementMain};
    return AudioObjectGetPropertyData(object, &a, 0, NULL, &size, out);
}

/* A device's text property, as UTF-8 that fits, or 0. */
static int text_of(AudioObjectID device, AudioObjectPropertySelector selector, char *out, size_t size) {
    CFStringRef s = NULL;
    if (get(device, selector, kAudioObjectPropertyScopeGlobal, sizeof s, &s) || !s) return 0;
    int ok = CFStringGetCString(s, out, (CFIndex)size, kCFStringEncodingUTF8) && out[0];
    CFRelease(s);
    return ok;
}

/* How many channels a device has for recording (`input`) or for playing. */
static uint32_t channels_of(AudioObjectID device, int input) {
    AudioObjectPropertyAddress a = {kAudioDevicePropertyStreamConfiguration, input ? kAudioObjectPropertyScopeInput : kAudioObjectPropertyScopeOutput, kAudioObjectPropertyElementMain};
    UInt32 size = 0;
    if (AudioObjectGetPropertyDataSize(device, &a, 0, NULL, &size) || size == 0) return 0;
    AudioBufferList *list = malloc(size);
    uint32_t count = 0;
    if (list && !AudioObjectGetPropertyData(device, &a, 0, NULL, &size, list))
        for (UInt32 i = 0; i < list->mNumberBuffers; i++) count += list->mBuffers[i].mNumberChannels;
    free(list);
    return count;
}

/* Whether a device is one that people choose: not the hidden device of a tap. */
static int listed(AudioObjectID device, int system) {
    char uid[512];
    if (!text_of(device, kAudioDevicePropertyDeviceUID, uid, sizeof uid)) return 0;
    if (strncmp(uid, TAP_PREFIX, strlen(TAP_PREFIX)) == 0) return 0;
    return channels_of(device, !system) > 0;
}

/* The process that a test plays its sound with, or 0. */
static pid_t test_player(void) {
    const char *pid = getenv("MEETILY_TAP_ONLY");
    return pid && *pid ? (pid_t)atoi(pid) : 0;
}

static int describe(AudioObjectID device, char *name, size_t name_size, char *label, size_t label_size) {
    return text_of(device, kAudioDevicePropertyDeviceUID, name, name_size) && text_of(device, kAudioObjectPropertyName, label, label_size);
}

static AudioObjectID find(const char *uid) {
    CFStringRef s = CFStringCreateWithCString(NULL, uid, kCFStringEncodingUTF8);
    if (!s) return kAudioObjectUnknown;
    AudioObjectID device = kAudioObjectUnknown;
    AudioObjectPropertyAddress a = {kAudioHardwarePropertyTranslateUIDToDevice, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
    UInt32 size = sizeof device;
    if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &a, sizeof s, &s, &size, &device)) device = kAudioObjectUnknown;
    CFRelease(s);
    return device;
}

static AudioObjectID default_device(int system) {
    AudioObjectID device = kAudioObjectUnknown;
    if (get(kAudioObjectSystemObject, system ? kAudioHardwarePropertyDefaultOutputDevice : kAudioHardwarePropertyDefaultInputDevice, kAudioObjectPropertyScopeGlobal, sizeof device, &device)) return kAudioObjectUnknown;
    return device;
}

/* What tells about a new rate: the device's own, and the tap's format. A Bluetooth headset goes from
 * 48 to 16 or 24 kHz when something uses its microphone. */
static void watch_rate(struct connection *c, int on) {
    AudioObjectPropertyAddress rate = {kAudioDevicePropertyNominalSampleRate, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
    AudioObjectPropertyAddress format = {kAudioTapPropertyFormat, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
    OSStatus (*tell)(AudioObjectID, const AudioObjectPropertyAddress *, AudioObjectPropertyListenerProc, void *) = on ? AudioObjectAddPropertyListener : AudioObjectRemovePropertyListener;
    if (c->device) tell(c->device, &rate, on_change, NULL);
    if (c->tap) tell(c->tap, &format, on_change, NULL);
}

/* Says how much sound was lost, on the thread that reads and not on Core Audio's. */
static void report(struct connection *c, uint64_t now, int last) {
    uint64_t missed = atomic_load_explicit(&c->missed, memory_order_relaxed), full = atomic_load_explicit(&c->full, memory_order_relaxed);
    if (missed + full == c->reported || (!last && now - c->reported_ns < REPORT_NS)) return;
    c->reported = missed + full;
    c->reported_ns = now;
    fprintf(stderr, "meetily: %s: %.2f s of sound were lost so far (%.2f s by Core Audio, %.2f s because nobody read them), and silence takes their place\n", c->tap ? "system audio" : "microphone",
            (double)(missed + full) / c->rate, (double)missed / c->rate, (double)full / c->rate);
}

void meetily_sound_close(uint64_t handle) {
    struct connection *c = from(handle);
    if (c->ring) watch_rate(c, 0);
    if (c->started) AudioDeviceStop(c->device, c->proc);
    if (c->proc) AudioDeviceDestroyIOProcID(c->device, c->proc);
    if (c->tap) {
        AudioHardwareDestroyAggregateDevice(c->device);
        AudioHardwareDestroyProcessTap(c->tap);
    }
    if (c->ring) report(c, 0, 1);
    if (c->converter) AudioConverterDispose(c->converter);
    free(c->staging);
    free(c->ring);
    free(c);
}

/* Core Audio is always there. */
uint64_t meetily_sound_connect(void) {
    struct connection *c = calloc(1, sizeof *c);
    if (!c) return 0;
    listen_once();
    c->seen = atomic_load(&changes);
    return (uint64_t)(uintptr_t)c;
}

/* Devices are watched from the start. */
void meetily_sound_watch(uint64_t handle) { from(handle)->seen = atomic_load(&changes); }

/* Whether anything has changed since the last call. */
int32_t meetily_sound_changed(uint64_t handle) {
    struct connection *c = from(handle);
    uint64_t now = atomic_load(&changes);
    int32_t changed = now != c->seen;
    c->seen = now;
    return changed;
}

/* Finds the default microphone, or the default speakers when `system` is set, and what to call it.
 * Returns 1 when there is one, 0 when there is none, -1 on failure. */
int32_t meetily_sound_default(uint64_t handle, int32_t system, uint8_t *name, size_t name_size, uint8_t *label, size_t label_size) {
    (void)handle;
    if (!system && test_player()) return 0;
    AudioObjectID device = default_device(system);
    if (device == kAudioObjectUnknown || !listed(device, system)) return 0;
    return describe(device, (char *)name, name_size, (char *)label, label_size);
}

/* Lists every microphone, or every speaker, as `name<TAB>label<NEWLINE>`. Returns how many bytes it
 * wrote, or -1 on failure. */
int64_t meetily_sound_devices(uint64_t handle, int32_t system, uint8_t *text, size_t size) {
    (void)handle;
    if (!system && test_player()) return 0;
    AudioObjectPropertyAddress a = {kAudioHardwarePropertyDevices, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
    UInt32 bytes = 0;
    if (AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &a, 0, NULL, &bytes)) return -1;
    AudioObjectID *all = malloc(bytes ? bytes : 1);
    if (!all || AudioObjectGetPropertyData(kAudioObjectSystemObject, &a, 0, NULL, &bytes, all)) {
        free(all);
        return -1;
    }
    size_t used = 0;
    for (UInt32 i = 0; i < bytes / sizeof *all; i++) {
        char name[512], label[512];
        if (!listed(all[i], system) || !describe(all[i], name, sizeof name, label, sizeof label)) continue;
        size_t n = strlen(name), d = strlen(label);
        if (n + d + 2 > size - used || strpbrk(name, "\t\n")) continue;
        for (size_t k = 0; k < d; k++)
            if (label[k] == '\n' || label[k] == '\t') label[k] = ' ';
        memcpy(text + used, name, n);
        text[used + n] = '\t';
        memcpy(text + used + n + 1, label, d);
        text[used + n + 1 + d] = '\n';
        used += n + d + 2;
    }
    free(all);
    return (int64_t)used;
}

/* Makes a hole for the frames that are owed. Returns 0 when too many holes wait already. */
static int make_hole(struct connection *c, uint64_t at) {
    if (c->owed == 0) return 1;
    uint32_t made = atomic_load_explicit(&c->holes_made, memory_order_relaxed);
    if (made - atomic_load_explicit(&c->holes_filled, memory_order_acquire) == HOLES) return 0;
    c->holes[made % HOLES] = (struct hole){at, c->owed};
    c->owed = 0;
    atomic_store_explicit(&c->holes_made, made + 1, memory_order_release);
    return 1;
}

/* Adds frames to the ring. When it is full, because nobody has read for seconds, they become part of
 * a hole, so that the sound after them keeps its place. */
static void put(struct connection *c, const AudioBufferList *in, uint32_t frames) {
    uint64_t w = atomic_load_explicit(&c->written, memory_order_relaxed), r = atomic_load_explicit(&c->taken, memory_order_acquire);
    if (w - r + frames > c->ring_frames || !make_hole(c, w)) {
        c->owed += frames;
        atomic_fetch_add_explicit(&c->full, frames, memory_order_relaxed);
        return;
    }
    uint32_t ch = c->channels;
    for (uint32_t f = 0; f < frames; f++) {
        float *to = c->ring + ((w + f) % c->ring_frames) * ch;
        if (!in) {
            for (uint32_t k = 0; k < ch; k++) to[k] = 0;
            continue;
        }
        /* Each buffer is a stream with its channels side by side. Only the first two count, as in
         * `to_mono`: the others of a microphone array can be in anti-phase and cancel the speech. */
        float first = 0, second = 0;
        uint32_t seen = 0;
        for (UInt32 b = 0; b < in->mNumberBuffers && seen < 2; b++) {
            const AudioBuffer *buffer = &in->mBuffers[b];
            const float *data = buffer->mData;
            uint32_t n = buffer->mNumberChannels;
            if (!data || buffer->mDataByteSize < (f + 1) * n * sizeof(float)) continue;
            for (uint32_t k = 0; k < n && seen < 2; k++) {
                float v = data[f * n + k];
                if (seen == 0) first = v;
                else second = v;
                seen++;
            }
        }
        if (ch == 1) to[0] = seen > 1 ? (first + second) / 2 : first;
        else {
            to[0] = first;
            to[1] = seen > 1 ? second : first;
        }
    }
    atomic_store_explicit(&c->written, w + frames, memory_order_release);
}

/* Whether a device is connected over Bluetooth, or -1 when Core Audio doesn't say. */
int32_t meetily_sound_bluetooth(uint64_t handle, const uint8_t *source, size_t source_size) {
    (void)handle;
    char uid[512];
    if (source_size == 0 || source_size >= sizeof uid) return -1;
    memcpy(uid, source, source_size);
    uid[source_size] = 0;
    AudioObjectID device = find(uid);
    UInt32 transport = kAudioDeviceTransportTypeUnknown;
    if (device == kAudioObjectUnknown || get(device, kAudioDevicePropertyTransportType, kAudioObjectPropertyScopeGlobal, sizeof transport, &transport)) return -1;
    if (transport == kAudioDeviceTransportTypeBluetooth || transport == kAudioDeviceTransportTypeBluetoothLE) return 1;
    return transport == kAudioDeviceTransportTypeUSB || transport == kAudioDeviceTransportTypeBuiltIn ? 0 : -1;
}

/* Whether this app may record microphones: 1, or 0 when nobody has been asked yet, or -1. */
int32_t meetily_sound_mic_permission(void) {
    switch ([AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio]) {
    case AVAuthorizationStatusAuthorized: return 1;
    case AVAuthorizationStatusNotDetermined: return 0;
    default: return -1;
    }
}

/* Asks for the microphone, unless that was decided before, and waits for the answer. macOS answers on a
 * thread of its own. */
int32_t meetily_sound_request_mic_permission(void) {
    @autoreleasepool {
        dispatch_semaphore_t answered = dispatch_semaphore_create(0);
        __block int32_t allowed = 0;
        [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio completionHandler:^(BOOL yes) {
            allowed = yes ? 1 : 0;
            dispatch_semaphore_signal(answered);
        }];
        dispatch_semaphore_wait(answered, DISPATCH_TIME_FOREVER);
        return allowed;
    }
}

/* Whether macOS lets this app make a tap. It has them from 14.2 on. A refusal by the user doesn't show
 * here: the tap is made all the same, and is silent. Nothing is recorded, so nobody is asked. */
int32_t meetily_sound_system_audio_permission(void) {
    if (@available(macOS 14.2, *)) {
        @autoreleasepool {
            CATapDescription *about = [[CATapDescription alloc] initStereoGlobalTapButExcludeProcesses:@[]];
            about.name = @"Meetily system audio";
            about.privateTap = YES;
            about.muteBehavior = CATapUnmuted;
            AudioObjectID tap = kAudioObjectUnknown;
            if (AudioHardwareCreateProcessTap(about, &tap) || tap == kAudioObjectUnknown) return 0;
            AudioHardwareDestroyProcessTap(tap);
            return 1;
        }
    }
    return 0;
}

static OSStatus arrive(AudioObjectID device, const AudioTimeStamp *now, const AudioBufferList *in, const AudioTimeStamp *in_time, AudioBufferList *out, const AudioTimeStamp *out_time, void *data) {
    (void)device, (void)now, (void)out, (void)out_time;
    struct connection *c = data;
    uint32_t frames = 0;
    for (UInt32 b = 0; b < in->mNumberBuffers; b++) {
        uint32_t n = in->mBuffers[b].mNumberChannels;
        if (n) {
            frames = in->mBuffers[b].mDataByteSize / (n * sizeof(float));
            break;
        }
    }
    if (frames == 0) return noErr;
    if (!atomic_load_explicit(&c->first_host, memory_order_relaxed)) {
        uint64_t host = in_time->mFlags & kAudioTimeStampHostTimeValid ? in_time->mHostTime : mach_absolute_time();
        atomic_store_explicit(&c->first_host, host ? host : 1, memory_order_relaxed);
    }
    /* Sound that Core Audio lost becomes a hole, so that the rest stays in time. */
    if (in_time->mFlags & kAudioTimeStampSampleTimeValid) {
        double gap = in_time->mSampleTime - c->next_sample;
        if (c->timed && gap >= 1 && gap < SLEPT_SECONDS * c->rate) {
            c->owed += (uint64_t)gap;
            atomic_fetch_add_explicit(&c->missed, (uint64_t)gap, memory_order_relaxed);
        }
        c->next_sample = in_time->mSampleTime + frames;
        c->timed = 1;
    }
    put(c, in, frames);
    return noErr;
}

static double nominal_rate(AudioObjectID device) {
    Float64 rate = 0;
    return get(device, kAudioDevicePropertyNominalSampleRate, kAudioObjectPropertyScopeGlobal, sizeof rate, &rate) ? 0 : rate;
}

/* The rate that a tap or a microphone records at now, or 0. */
static double rate_of(AudioObjectID object, int tap) {
    AudioStreamBasicDescription format = {0};
    OSStatus failed = tap ? get(object, kAudioTapPropertyFormat, kAudioObjectPropertyScopeGlobal, sizeof format, &format)
                          : get(object, kAudioDevicePropertyStreamFormat, kAudioObjectPropertyScopeInput, sizeof format, &format);
    if (!failed && format.mSampleRate > 0) return format.mSampleRate;
    return tap ? 0 : nominal_rate(object);
}

static AudioObjectID process_of(pid_t pid) {
    AudioObjectID process = kAudioObjectUnknown;
    AudioObjectPropertyAddress a = {kAudioHardwarePropertyTranslatePIDToProcessObject, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
    UInt32 size = sizeof process;
    if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &a, sizeof pid, &pid, &size, &process)) return kAudioObjectUnknown;
    return process;
}

/* A tap, and a private device to record it from. Without `chosen` it hears everything that plays, as
 * in the Rust app, and otherwise only what goes to the speakers that the user has picked. Only this
 * app's own sound is left out. */
static int open_tap(struct connection *c, const char *uid, int chosen) {
    if (@available(macOS 14.2, *)) {
        @autoreleasepool {
            AudioObjectID self = process_of(getpid()), player = test_player() ? process_of(test_player()) : kAudioObjectUnknown;
            NSArray<NSNumber *> *mine = self == kAudioObjectUnknown ? @[] : @[ @(self) ];
            NSString *device = [NSString stringWithUTF8String:uid];
            NSArray<NSNumber *> *only = player == kAudioObjectUnknown ? @[] : @[ @(player) ];
            CATapDescription *about = test_player() && chosen ? [[CATapDescription alloc] initWithProcesses:only andDeviceUID:device withStream:0]
                                    : test_player() ? [[CATapDescription alloc] initStereoMixdownOfProcesses:only]
                                    : chosen ? [[CATapDescription alloc] initExcludingProcesses:mine andDeviceUID:device withStream:0]
                                             : [[CATapDescription alloc] initStereoGlobalTapButExcludeProcesses:mine];
            about.name = @"Meetily system audio";
            about.privateTap = YES;
            about.muteBehavior = test_player() ? CATapMuted : CATapUnmuted;
            if (AudioHardwareCreateProcessTap(about, &c->tap) || c->tap == kAudioObjectUnknown) {
                c->tap = 0;
                return 0;
            }
            NSString *tap_uid = about.UUID.UUIDString;
            NSString *own = [NSString stringWithFormat:@"%s%@", TAP_PREFIX, NSUUID.UUID.UUIDString];
            NSDictionary *aggregate = @{
                @kAudioAggregateDeviceUIDKey : own,
                @kAudioAggregateDeviceNameKey : @"Meetily system audio",
                @kAudioAggregateDeviceIsPrivateKey : @YES,
                @kAudioAggregateDeviceTapAutoStartKey : @YES,
                @kAudioAggregateDeviceTapListKey : @[ @{@kAudioSubTapUIDKey : tap_uid, @kAudioSubTapDriftCompensationKey : @YES} ],
            };
            if (AudioHardwareCreateAggregateDevice((__bridge CFDictionaryRef)aggregate, &c->device) || c->device == kAudioObjectUnknown) return 0;
            c->rate = rate_of(c->tap, 1);
            return c->rate > 0;
        }
    }
    return 0;
}

/* Whether the user has said no to the microphone. macOS asks when a recording first starts, and hands
 * out silence until there is an answer. */
static int microphone_refused(void) {
    AVAuthorizationStatus status = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
    return status == AVAuthorizationStatusDenied || status == AVAuthorizationStatusRestricted;
}

/* Whether another app plays sound now that a tap would hear. */
static int others_play(struct connection *c) {
    AudioObjectPropertyAddress a = {kAudioHardwarePropertyProcessObjectList, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
    UInt32 bytes = 0;
    if (AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &a, 0, NULL, &bytes) || bytes == 0) return 0;
    AudioObjectID *all = malloc(bytes);
    int plays = 0;
    if (all && !AudioObjectGetPropertyData(kAudioObjectSystemObject, &a, 0, NULL, &bytes, all)) {
        for (UInt32 i = 0; i < bytes / sizeof *all && !plays; i++) {
            pid_t pid = 0;
            UInt32 on = 0;
            if (get(all[i], kAudioProcessPropertyPID, kAudioObjectPropertyScopeGlobal, sizeof pid, &pid) || pid == getpid() || (test_player() && pid != test_player())) continue;
            if (get(all[i], kAudioProcessPropertyIsRunningOutput, kAudioObjectPropertyScopeGlobal, sizeof on, &on) || !on) continue;
            AudioObjectID devices[32];
            AudioObjectPropertyAddress used = {kAudioProcessPropertyDevices, kAudioObjectPropertyScopeOutput, kAudioObjectPropertyElementMain};
            UInt32 size = sizeof devices;
            if (AudioObjectGetPropertyData(all[i], &used, 0, NULL, &size, devices)) continue;
            for (UInt32 k = 0; k < size / sizeof devices[0]; k++) plays |= devices[k] == c->watched;
        }
    }
    free(all);
    return plays;
}

/* Whether macOS keeps the sound from this app: 1 when the user has said no to the microphone, 2 when
 * the sound of other apps seems to be refused, and 0 otherwise. macOS doesn't say whether it lets an
 * app record others. It only hands out silence, so this goes by whether another app plays meanwhile. */
int32_t meetily_sound_refused(uint64_t handle, int32_t system) {
    if (!system) return test_player() ? 0 : microphone_refused();
    struct connection *c = from(handle);
    return c && c->deaf_ns && host_ns(mach_absolute_time()) - c->deaf_ns >= DEAF_NS ? 2 : 0;
}

/* Starts recording, converted to 32-bit float at 48 kHz. Keeps up to four seconds for a thread
 * that is busy. `chosen` says that the user has picked this device, and doesn't just use the default
 * one. Returns 0 on failure. */
int32_t meetily_sound_record(uint64_t handle, const uint8_t *source, size_t source_size, uint32_t channels, int32_t chosen) {
    struct connection *c = from(handle);
    char uid[512];
    if (source_size == 0 || source_size >= sizeof uid || (channels != 1 && channels != 2)) return 0;
    memcpy(uid, source, source_size);
    uid[source_size] = 0;
    AudioObjectID device = find(uid);
    if (device == kAudioObjectUnknown) return 0;
    c->channels = channels;
    c->watched = device;
    if (channels == 2) {
        if (!open_tap(c, uid, chosen)) return 0;
    } else {
        if (microphone_refused()) return 0;
        c->device = device;
        c->rate = rate_of(device, 0);
        if (c->rate <= 0) return 0;
    }
    c->ring_frames = (size_t)(c->rate * 4);
    c->ring = calloc(c->ring_frames * channels, sizeof(float));
    if (!c->ring) return 0;
    c->rates = atomic_load(&changes);
    c->opened_ns = c->checked_ns = c->reported_ns = host_ns(mach_absolute_time());
    watch_rate(c, 1);
    if (c->rate != RATE) {
        AudioStreamBasicDescription in = {c->rate, kAudioFormatLinearPCM, kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked, 4 * channels, 1, 4 * channels, channels, 32, 0};
        AudioStreamBasicDescription out = in;
        out.mSampleRate = RATE;
        if (AudioConverterNew(&in, &out, &c->converter)) return 0;
        UInt32 quality = kAudioConverterQuality_High;
        AudioConverterSetProperty(c->converter, kAudioConverterSampleRateConverterQuality, sizeof quality, &quality);
    }
    if (AudioDeviceCreateIOProcID(c->device, arrive, c, &c->proc)) return 0;
    if (AudioDeviceStart(c->device, c->proc)) return 0;
    c->started = 1;
    return 1;
}

/* The first hole that waits, or NULL. */
static const struct hole *next_hole(struct connection *c) {
    uint32_t filled = atomic_load_explicit(&c->holes_filled, memory_order_relaxed);
    return atomic_load_explicit(&c->holes_made, memory_order_acquire) == filled ? NULL : &c->holes[filled % HOLES];
}

/* Whether there is anything to hand out. What `arrive` did before it wrote the frames can be seen
 * after this. */
static int waiting(struct connection *c) { return atomic_load_explicit(&c->written, memory_order_acquire) != atomic_load_explicit(&c->taken, memory_order_relaxed) || next_hole(c); }

/* Hands out up to `most` frames: what is in the ring, with silence in its holes. */
static uint64_t take(struct connection *c, float *out, uint64_t most) {
    uint64_t w = atomic_load_explicit(&c->written, memory_order_acquire), r = atomic_load_explicit(&c->taken, memory_order_relaxed), done = 0;
    uint32_t ch = c->channels;
    while (done < most) {
        const struct hole *hole = next_hole(c);
        uint64_t left = most - done;
        if (hole && hole->at == r) {
            uint64_t n = hole->frames - c->filled < left ? hole->frames - c->filled : left;
            memset(out + done * ch, 0, n * ch * sizeof(float));
            c->filled += n;
            done += n;
            if (c->filled == hole->frames) {
                c->filled = 0;
                atomic_fetch_add_explicit(&c->holes_filled, 1, memory_order_release);
            }
            continue;
        }
        uint64_t n = (hole && hole->at < w ? hole->at : w) - r;
        if (n == 0) break;
        if (n > left) n = left;
        for (uint64_t f = 0; f < n; f++) memcpy(out + (done + f) * ch, c->ring + ((r + f) % c->ring_frames) * ch, ch * sizeof(float));
        done += n;
        r += n;
    }
    atomic_store_explicit(&c->taken, r, memory_order_release);
    return done;
}

static OSStatus feed(AudioConverterRef converter, UInt32 *packets, AudioBufferList *data, AudioStreamPacketDescription **about, void *user) {
    (void)converter, (void)about;
    struct connection *c = user;
    uint64_t frames = *packets;
    if (!waiting(c)) {
        *packets = 0;
        return EMPTY;
    }
    if (frames > c->staging_frames) {
        float *more = realloc(c->staging, frames * c->channels * sizeof(float));
        if (!more) {
            *packets = 0;
            return EMPTY;
        }
        c->staging = more;
        c->staging_frames = frames;
    }
    frames = take(c, c->staging, frames);
    *packets = (UInt32)frames;
    data->mNumberBuffers = 1;
    data->mBuffers[0].mNumberChannels = c->channels;
    data->mBuffers[0].mDataByteSize = (UInt32)(frames * c->channels * sizeof(float));
    data->mBuffers[0].mData = c->staging;
    return noErr;
}

/* Whether what is recorded is still there and as it was. With another rate, or without the user's
 * leave, the stream has to be opened anew. */
static int alive(struct connection *c, uint64_t now) {
    UInt32 on = 0;
    uint64_t seen = atomic_load(&changes);
    if (seen != c->rates || now - c->checked_ns >= CHECK_NS) {
        c->rates = seen;
        c->checked_ns = now;
        double rate = rate_of(c->tap ? c->tap : c->device, c->tap != 0);
        double before = c->rate;
        if (c->tap && rate == before) {
            rate = nominal_rate(c->device);
            if (c->device_rate == 0 && now - c->opened_ns >= CHECK_NS) c->device_rate = rate;
            before = c->device_rate;
        }
        if (rate > 0 && before > 0 && rate != before) {
            fprintf(stderr, "meetily: %s: the rate went from %.0f to %.0f Hz\n", c->tap ? "system audio" : "microphone", before, rate);
            return 0;
        }
        if (!c->tap && microphone_refused()) return 0;
        if (c->tap && !c->heard) {
            if (!others_play(c)) c->deaf_ns = 0;
            else if (!c->deaf_ns) c->deaf_ns = now;
        }
    }
    return !get(c->watched, kAudioDevicePropertyDeviceIsAlive, kAudioObjectPropertyScopeGlobal, sizeof on, &on) && on;
}

/* Copies what has arrived. Sets when the stream's first sample was captured, and the number of the
 * first frame copied, counted from there. Returns how many samples it copied, 0 when none are
 * waiting, or -1 when the device is gone or has changed. */
int64_t meetily_sound_read(uint64_t handle, float *out, size_t size, uint64_t *start_ns, uint64_t *first_frame) {
    struct connection *c = from(handle);
    uint64_t room = size / c->channels, frames = 0, now = host_ns(mach_absolute_time());
    *first_frame = c->consumed;
    int some = waiting(c);
    /* After the look at what waits, so that sound never comes without its time. */
    uint64_t host = atomic_load_explicit(&c->first_host, memory_order_relaxed);
    *start_ns = host ? host_ns(host) : 0;
    if (room > 0 && some) {
        if (!c->converter) frames = take(c, out, room);
        else {
            UInt32 packets = (UInt32)room;
            AudioBufferList list = {1, {{c->channels, (UInt32)(room * c->channels * sizeof(float)), out}}};
            OSStatus status = AudioConverterFillComplexBuffer(c->converter, feed, c, &packets, &list, NULL);
            if (status != noErr && status != EMPTY) return -1;
            frames = packets;
        }
    }
    c->consumed += frames;
    for (uint64_t i = 0; i < frames * c->channels && !c->heard; i++) c->heard = out[i] != 0;
    if (c->heard) c->deaf_ns = 0;
    report(c, now, 0);
    if (frames > 0) return (int64_t)(frames * c->channels);
    return alive(c, now) ? 0 : -1;
}
