#!/usr/bin/env python3
"""Synthesise the default NeonTV interface sounds (original, CC0).

Writes 22.05 kHz mono 16-bit WAV files. Run from the repository root:
    python3 tools/gen-sounds.py crates/neontv-assets/builtin/themes/neon-default/sounds
"""
import math, random, struct, sys, wave, os

RATE = 22050

def env(i, n, attack=0.005, release=0.6):
    t = i / RATE
    dur = n / RATE
    a = min(1.0, t / attack) if attack > 0 else 1.0
    r = max(0.0, 1.0 - (t / dur)) ** (1.0 / max(release, 1e-3))
    return a * r

def tone(freq, dur, vol=0.5, shape="sine", attack=0.004, release=0.5, slide=0.0):
    n = int(RATE * dur)
    out = []
    phase = 0.0
    for i in range(n):
        f = freq * (1.0 + slide * i / n)
        phase += 2 * math.pi * f / RATE
        if shape == "sine":
            s = math.sin(phase)
        elif shape == "tri":
            s = 2 / math.pi * math.asin(math.sin(phase))
        else:  # soft square
            s = math.tanh(3 * math.sin(phase))
        out.append(s * vol * env(i, n, attack, release))
    return out

def mix(*parts, offsets=None):
    offsets = offsets or [0.0] * len(parts)
    length = max(int(o * RATE) + len(p) for p, o in zip(parts, offsets))
    out = [0.0] * length
    for p, o in zip(parts, offsets):
        start = int(o * RATE)
        for i, s in enumerate(p):
            out[start + i] += s
    return out

def noise(dur, vol=0.3, seed=7):
    rnd = random.Random(seed)
    n = int(RATE * dur)
    out, prev = [], 0.0
    for i in range(n):
        prev = prev * 0.85 + rnd.uniform(-1, 1) * 0.15  # low-passed noise
        out.append(prev * vol * 4 * math.sin(math.pi * i / n))
    return out

def write(path, samples):
    peak = max(1e-9, max(abs(s) for s in samples))
    scale = min(1.0, 0.9 / peak)
    with wave.open(path, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(b"".join(struct.pack("<h", int(max(-1, min(1, s * scale)) * 32767)) for s in samples))

def main(out):
    os.makedirs(out, exist_ok=True)
    cues = {
        "tile_hover": tone(1760, 0.045, 0.35, "sine", release=0.3),
        "tile_select": mix(tone(880, 0.07, 0.4, "tri"), tone(1320, 0.11, 0.4, "tri"), offsets=[0, 0.05]),
        "back": mix(tone(988, 0.07, 0.35, "tri"), tone(659, 0.12, 0.35, "tri"), offsets=[0, 0.06]),
        "page_flip": mix(noise(0.16, 0.25), tone(520, 0.16, 0.12, "sine", slide=0.8)),
        "error": mix(tone(196, 0.18, 0.4, "square"), tone(185, 0.22, 0.35, "square"), offsets=[0, 0.09]),
        "install_done": mix(tone(523, 0.18, 0.3, "tri"), tone(659, 0.2, 0.3, "tri"), tone(784, 0.35, 0.3, "tri"), offsets=[0, 0.08, 0.16]),
        "startup": mix(*(tone(f, 1.2 - k * 0.15, 0.22, "sine", attack=0.02, release=1.4) for k, f in enumerate([262, 330, 392, 523, 659])),
                       offsets=[k * 0.12 for k in range(5)]),
        "mode_switch": mix(tone(440, 0.12, 0.3, "sine", slide=0.5), tone(880, 0.16, 0.25, "sine"), offsets=[0, 0.07]),
    }
    for name, samples in cues.items():
        write(os.path.join(out, name + ".wav"), samples)
        print(name, len(samples) / RATE, "s")

if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "sounds")
