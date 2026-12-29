"""Makes the sounds that `live.sh` and `live_mac.sh` play, and checks what was recorded."""
import array
import glob
import json
import math
import subprocess
import sys

RATE = 48000


def tone(hz, seconds, on):
    """A tone that sounds for the first `on` seconds of every second."""
    return array.array("f", (0.2 * math.sin(2 * math.pi * hz * i / RATE) if i % RATE < on * RATE else 0.0 for i in range(seconds * RATE)))


def loudness(samples, hz, at):
    """How much of `hz` there is in the 50 ms from `at` seconds."""
    start, count = int(at * RATE), RATE // 20
    part = samples[start:start + count]
    a = sum(x * math.cos(2 * math.pi * hz * i / RATE) for i, x in enumerate(part))
    b = sum(x * math.sin(2 * math.pi * hz * i / RATE) for i, x in enumerate(part))
    return 2 * math.hypot(a, b) / count


def rest(samples, hz, at):
    """How loud everything but `hz` is in the 50 ms from `at` seconds, as a tone of that loudness."""
    start, count = int(at * RATE), RATE // 20
    power = 2 * sum(x * x for x in samples[start:start + count]) / count
    return math.sqrt(max(power - loudness(samples, hz, at) ** 2, 0))


def main():
    command, folder = sys.argv[1:3]
    if command == "sounds":
        open(f"{folder}/voice.f32", "wb").write(tone(1000, 60, 1).tobytes())
        open(f"{folder}/system.f32", "wb").write(tone(3000, 60, 1).tobytes())
        clicks = array.array("f", (0.5 if i % RATE < 24 else 0.0 for i in range(60 * RATE)))
        open(f"{folder}/clicks.f32", "wb").write(clicks.tobytes())
        return
    case, seconds = sys.argv[3], float(sys.argv[4])
    [recording] = glob.glob(f"{folder}/recordings/*")
    raw = subprocess.run(["ffmpeg", "-loglevel", "error", "-i", f"{recording}/audio.mp4", "-f", "f32le", "-ac", "1", "-"], check=True, capture_output=True).stdout
    samples = array.array("f", raw[:len(raw) // 4 * 4])
    length = len(samples) / RATE
    about = json.load(open(f"{recording}/metadata.json"))
    print(f"{length:.2f} s recorded, metadata says {about['duration_seconds']:.2f} s, {about['devices']}")
    if case == "sync":
        # The microphone's high-pass filter and gain change its clicks but not their place.
        heard, last = [], -RATE
        for i, x in enumerate(samples):
            if abs(x) > 0.1 and i - last > 96:
                heard.append(i)
                last = i
            elif abs(x) > 0.1:
                last = i
        apart = [(b - a) * 1000 / RATE for a, b in zip(heard, heard[1:]) if b - a < RATE / 2]
        print(f"{len(heard)} clicks, milliseconds between the two sources: {[round(x, 1) for x in apart]}")
        return
    times = [t / 20 for t in range(int(length * 20) - 1)]
    heard = {}
    for name, hz in ("microphone", 1000), ("system", 3000):
        gaps = [t for t in times if loudness(samples, hz, t) < 0.02]
        heard[name] = (len(times) - len(gaps)) / 20
        print(f"{name}: heard for {heard[name]:.2f} s, silent for {len(gaps) / 20:.2f} s, at {gaps[0] if gaps else None} to {gaps[-1] if gaps else None}")
    assert about["status"] == "completed" and abs(length - about["duration_seconds"]) < 0.05
    assert seconds - 0.2 < length < seconds + 0.5
    assert heard["system"] >= length / 2, "the recording has too little of the sound that was played"
    if case == "tap":
        # Only the process that plays the tone is recorded, and no microphone.
        assert about["devices"]["microphone"] is None, "a microphone was recorded"
        assert heard["microphone"] == 0, "the recording has a sound that nobody played"
        loud = [rest(samples, 3000, t) for t in times]
        print(f"everything but the tone: {max(loud):.4f} at the most")
        # Where the tone starts it isn't a pure one.
        assert sum(x > 0.02 for x in loud) <= 2, "the recording has more than the tone"
    else:
        assert heard["microphone"] >= length / 2, "the recording has too little of the microphone"


main()
