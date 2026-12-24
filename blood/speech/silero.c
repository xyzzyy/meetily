// The weights of Silero VAD v4 at 16 kHz, built into the app. See `network.blood` for their order.
#include <stdint.h>
#include <string.h>

static const unsigned char weights[] = {
#embed "silero_v4_16k.f32"
};

// Little-endian floats, as on every platform the app runs on.
int32_t meetily_silero_weights(float *out, uint64_t count) {
    if (count != sizeof weights / sizeof(float)) return 0;
    memcpy(out, weights, sizeof weights);
    return 1;
}
