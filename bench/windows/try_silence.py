"""Does the model miss the first words after a long silence? One clip, a
silence, another clip; what is wrong in the second. Several ways to go on after
an end."""
import random, sys
from pathlib import Path
import numpy as np, sherpa_onnx as so, opencc
import measure as m

d, out = Path(sys.argv[1]), Path(sys.argv[2])
f = lambda n: str(d / n)
taiwan = opencc.OpenCC("s2tw")


def model(rule1, endpoint=True):
    return so.OnlineRecognizer.from_transducer(tokens=f("tokens.txt"), encoder=f("encoder.int8.onnx"), decoder=f("decoder.onnx"), joiner=f("joiner.int8.onnx"), num_threads=4,
        enable_endpoint_detection=endpoint, rule1_min_trailing_silence=rule1, rule2_min_trailing_silence=0.7, rule3_min_utterance_length=30)


def run(r, sound, second, again):
    """again: None resets, else seconds heard again by a new stream; the first
    for an end after words, the second for one after silence."""
    s, base, words = r.create_stream(), 0.0, []
    def take():
        ts, tokens = r.timestamps(s), r.tokens(s)
        start = r.start_time(s)
        words.extend((base + start + t, w) for t, w in zip(ts, tokens))
    at, step = 0, 4800
    while at < len(sound):
        s.accept_waveform(48000, sound[at:at + step]); at += step
        while r.is_ready(s):
            r.decode_stream(s)
            if r.is_endpoint(s):
                spoke = bool(r.tokens(s))
                take()
                back = again and again[0 if spoke else 1]
                if back is None:
                    r.reset(s)
                else:
                    begin = max(0, at - int(back * 48000))
                    s, base = r.create_stream(), begin / 48000
                    s.accept_waveform(48000, sound[begin:at])
    s.accept_waveform(48000, np.zeros(48000, dtype=np.float32)); s.input_finished()
    while r.is_ready(s):
        r.decode_stream(s)
    take()
    return m.tokens(taiwan.convert("".join(w for t, w in words if t >= second - 0.3)))


texts = {c[0]: c[2] for c in m.rows(m.HERE / "clips.tsv")}
clips = [r for i, r in enumerate(m.rows(out / "list.tsv")) if i % 2 == 0]
dice = np.random.default_rng(1)
ways = {"reset": (model(2.4), None), "reset, no end in silence": (model(1e6), None), "no ends": (model(2.4, False), None),
        "new after silence": (model(2.4), (None, 1.0)), "new after any": (model(2.4), (0.5, 1.0)), "new after silence, 1.5": (model(2.4), (None, 1.5))}
for noise in (0.0, 0.0005):
    for secs in (1.5, 8, 25):
        for name, (r, again) in ways.items():
            wrong = total = 0
            head = []
            for i, c in enumerate(clips):
                a, b = clips[i - 1], c
                one, two = (m.sound(out / x[0])[int(float(x[3]) * 48000):int(float(x[4]) * 48000)] for x in (a, b))
                first = np.concatenate([np.zeros(24000, dtype=np.float32), one, np.zeros(int(secs * 48000), dtype=np.float32)])
                sound = np.concatenate([first, two, np.zeros(96000, dtype=np.float32)])
                if noise:
                    sound = sound + dice.normal(0, noise, len(sound)).astype(np.float32)
                want, got = m.tokens(texts[b[2]]), run(r, sound, len(first) / 48000, again)
                wrong, total = wrong + m.errors(want, got), total + len(want)
                if not set(want[:3]) & set(got[:4]):
                    head.append(b[0])
            print(f"noise {noise} silence {secs:4} {name:26} {100 * wrong / total:5.1f}% wrong, beginning lost in {len(head)} of {len(clips)}: {' '.join(head[:6])}", flush=True)
