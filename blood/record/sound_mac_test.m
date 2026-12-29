/* Tests the parts of `sound_mac.m` that need no device: lost sound keeps its place in the stream.
 * `test_mac.sh` runs this. */
#include "sound_mac.m"

static int failed;
#define CHECK(what) \
    if (!(what)) { \
        fprintf(stderr, "sound_mac_test.m:%d: %s\n", __LINE__, #what); \
        failed = 1; \
    }

/* A stream of one channel without a device, with a ring of `room` frames. */
static struct connection *stream(double rate, size_t room) {
    struct connection *c = calloc(1, sizeof *c);
    c->channels = 1;
    c->rate = rate;
    c->ring_frames = room;
    c->ring = calloc(room, sizeof(float));
    return c;
}

/* Delivers `count` frames that all are `value`, which begin at `at` of the device's time. */
static void deliver(struct connection *c, float value, uint32_t count, double at) {
    float *data = malloc(count * sizeof(float));
    for (uint32_t i = 0; i < count; i++) data[i] = value;
    AudioBufferList list = {1, {{1, count * (UInt32)sizeof(float), data}}};
    AudioTimeStamp time = {.mSampleTime = at, .mHostTime = 1, .mFlags = kAudioTimeStampSampleTimeValid | kAudioTimeStampHostTimeValid};
    arrive(0, &time, &list, &time, NULL, &time, c);
    free(data);
}

/* How many of the frames are `value`. */
static uint64_t count(const float *data, uint64_t frames, float value) {
    uint64_t n = 0;
    for (uint64_t i = 0; i < frames; i++) n += data[i] == value;
    return n;
}

/* Core Audio loses 6 s, which is more than the ring holds. */
static void long_dropout(void) {
    struct connection *c = stream(100, 400);
    float out[1000];
    deliver(c, 1, 100, 0);
    deliver(c, 2, 100, 700);
    CHECK(take(c, out, 50) == 50 && count(out, 50, 1) == 50);
    CHECK(take(c, out, 300) == 300 && count(out, 50, 1) == 50 && count(out + 50, 250, 0) == 250);
    CHECK(take(c, out, 1000) == 450 && count(out, 350, 0) == 350 && count(out + 350, 100, 2) == 100);
    CHECK(!waiting(c) && atomic_load(&c->missed) == 600 && atomic_load(&c->full) == 0);
    /* The computer slept: that isn't lost sound. */
    deliver(c, 3, 100, 2000);
    CHECK(take(c, out, 1000) == 100 && count(out, 100, 3) == 100);
}

/* Nobody reads for 7 s, and the ring holds 4. */
static void overflow(void) {
    struct connection *c = stream(100, 400);
    float out[1000];
    for (int i = 0; i < 7; i++) deliver(c, (float)(i + 1), 100, 100.0 * i);
    CHECK(atomic_load(&c->full) == 300);
    CHECK(take(c, out, 200) == 200 && count(out, 100, 1) == 100 && count(out + 100, 100, 2) == 100);
    deliver(c, 8, 100, 700);
    /* 3 and 4 are there, 5 to 7 are silence, and 8 is where it belongs. */
    CHECK(take(c, out, 1000) == 600);
    CHECK(count(out, 100, 3) == 100 && count(out + 100, 100, 4) == 100 && count(out + 200, 300, 0) == 300 && count(out + 500, 100, 8) == 100);
}

/* More holes than can wait: the time still adds up. */
static void many_holes(void) {
    struct connection *c = stream(100, 4000);
    float out[4000];
    for (int i = 0; i < 100; i++) deliver(c, 1, 10, 20.0 * i);
    uint64_t got = take(c, out, 4000);
    deliver(c, 2, 10, 2000);
    got += take(c, out + got, 4000 - got);
    CHECK(got == 2010 && out[2000] == 2 && out[1999] == 0);
}

/* Silence goes through the converter too, and later sound has its place. */
static void converted(void) {
    struct connection *c = stream(16000, 64000);
    AudioStreamBasicDescription in = {16000, kAudioFormatLinearPCM, kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked, 4, 1, 4, 1, 32, 0}, to = in;
    to.mSampleRate = RATE;
    CHECK(!AudioConverterNew(&in, &to, &c->converter));
    deliver(c, 0.5f, 16000, 0);
    deliver(c, 0.5f, 16000, 16000 * 6);
    float *out = malloc(9600 * sizeof(float));
    uint64_t frames = 0, back = 0, start = 0, first = 0;
    for (int i = 0; i < 100; i++) {
        /* No device: what `read` says at the end is of no interest. */
        int64_t got = meetily_sound_read((uint64_t)(uintptr_t)c, out, 9600, &start, &first);
        if (got <= 0) break;
        CHECK(first == frames);
        for (int64_t k = 0; k < got && !back; k++)
            if (frames + (uint64_t)k > 2 * RATE && out[k] > 0.25f) back = frames + (uint64_t)k;
        frames += (uint64_t)got;
    }
    CHECK(back > 6 * RATE - 480 && back < 6 * RATE + 480);
    CHECK(frames > 7 * RATE - 960 && frames <= 7 * RATE);
    CHECK(start != 0);
    free(out);
}

/* One thread delivers while another reads, with holes in between. */
static void two_threads(void) {
    struct connection *c = stream(1000, 500);
    const int rounds = 20000;
    __block _Atomic int over = 0;
    dispatch_group_t group = dispatch_group_create();
    dispatch_group_async(group, dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0), ^{
        for (int i = 0; i < rounds; i++) {
            /* Every frame has its own time as its value, and every seventh delivery is lost. */
            float data[10];
            for (int k = 0; k < 10; k++) data[k] = (float)(i * 10 + k + 1);
            if (i % 7 == 3) continue;
            AudioBufferList list = {1, {{1, sizeof data, data}}};
            AudioTimeStamp time = {.mSampleTime = i * 10.0, .mHostTime = 1, .mFlags = kAudioTimeStampSampleTimeValid | kAudioTimeStampHostTimeValid};
            arrive(0, &time, &list, &time, NULL, &time, c);
            if (i % 50 == 0) usleep(100);
        }
        atomic_store(&over, 1);
    });
    uint64_t at = 0, wrong = 0, sound = 0;
    float out[64];
    for (;;) {
        int last = atomic_load(&over);
        uint64_t n = take(c, out, 64);
        for (uint64_t i = 0; i < n; i++) {
            if (out[i] != 0) sound++;
            if (out[i] != 0 && out[i] != (float)(at + i + 1)) wrong++;
        }
        at += n;
        if (last && n == 0) break;
    }
    dispatch_group_wait(group, DISPATCH_TIME_FOREVER);
    CHECK(wrong == 0 && sound > 0);
    CHECK(at + c->owed == (uint64_t)rounds * 10);
}

int main(void) {
    long_dropout();
    overflow();
    many_holes();
    converted();
    two_threads();
    if (!failed) puts("sound_mac: ok");
    return failed;
}
