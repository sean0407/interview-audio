"""How well and how fast a speech model writes down made-up speech. What it
needs, what it found and what that is worth is in README.md.

  measure.py make   KOKORO OUT         speak clips.tsv: OUT/*.wav, OUT/list.tsv
  measure.py say    OUT                the same with the voices of a Mac
  measure.py hear   KIND MODEL OUT TO  KIND: x-asr or qwen; TO: a .tsv
  measure.py report OUT TO...          each TO, for what is in OUT
  measure.py score  OUT BASE TO [BUT]  TO against BASE, for the same sounds;
                                       BUT: terms to leave out, "m01:RAG,p02:x"
  measure.py check                     the counting itself; needs nothing

list.tsv has: wav, language, clip, where the speech starts and ends (seconds),
words the voice can't say. Every .tsv of a model has: wav, seconds from the
start of the speech to the first word written, from its end to the last one,
seconds of computing, seconds of sound, text, and the text before it was
changed to the characters of Taiwan.
"""
import array, itertools, os, random, re, subprocess, sys, threading, time, unicodedata, wave
from pathlib import Path

HERE = Path(__file__).parent
RATE = 48000
# Voices of kokoro-multi-lang-v1_1: 0-2 speak English, the others Chinese.
VOICES = {"zh-TW": [5, 30, 60, 90], "en-US": [0, 1, 2]}
LOUD = 0.01
ALLOWED = 5
PAUSE = 0.6  # So much silence ends a sentence.
# Its lexicon may lack these, and it leaves out what that lacks.
SPOKEN = {
    "ab": "ˌ A b ˈ i", "dashboard": "d ˈ æ ʃ b ˌ ɔ ɹ d", "django": "ʤ ˈ æ ŋ ɡ O", "docker": "d ˈ ɑ k ə ɹ",
    "github": "ɡ ˈ ɪ t h ˌ ʌ b", "jira": "ʤ ˈ ɪ ɹ ə", "kpi": "k ˌ A p ˌ i ˈ I", "kubernetes": "k ˌ u b ə ɹ n ˈ ɛ t i z",
    "postgresql": "p ˈ O s t ɡ ɹ ˌ ɛ s k j ˌ u ˈ ɛ l", "redis": "ɹ ˈ ɛ d ɪ s", "stakeholder": "s t ˈ A k h ˌ O l d ə ɹ",
    "stakeholders": "s t ˈ A k h ˌ O l d ə ɹ z", "terraform": "t ˈ ɛ ɹ ə f ˌ ɔ ɹ m", "typescript": "t ˈ I p s k ɹ ˌ ɪ p t",
}


def rows(path):
    lines = Path(path).read_text(encoding="utf-8").splitlines()
    return [l.split("\t") for l in lines if l and not l.startswith("#")]


def write(path, table):
    Path(path).write_text("".join("\t".join(map(str, r)) + "\n" for r in table), encoding="utf-8")


# ---- the speech ----

def make(kokoro, out):
    import opencc, sherpa_onnx as so
    d, out = Path(kokoro), Path(out)
    out.mkdir(parents=True, exist_ok=True)
    files = [d / "lexicon-us-en.txt", d / "lexicon-zh.txt"]
    known = {l.split()[0].lower() for f in files for l in f.read_text(encoding="utf-8").splitlines() if l.strip()}
    sounds = {l.split()[0] for l in (d / "tokens.txt").read_text(encoding="utf-8").splitlines() if l.strip()}
    more = {w: p for w, p in SPOKEN.items() if w not in known}
    assert all(p in sounds for ps in more.values() for p in ps.split()), "a sound it doesn't have"
    print("words added to its lexicon:", ", ".join(more) or "none")
    extra = out / "lexicon-more.txt"
    extra.write_text("".join(f"{w} {p}\n" for w, p in more.items()), encoding="utf-8")
    known |= set(more)
    lexicon = ",".join(map(str, [*files, extra]))
    voice = so.OfflineTtsKokoroModelConfig(model=str(d / "model.onnx"), voices=str(d / "voices.bin"), tokens=str(d / "tokens.txt"), lexicon=lexicon)
    tts = so.OfflineTts(so.OfflineTtsConfig(model=so.OfflineTtsModelConfig(kokoro=voice, num_threads=4)))
    simplified = opencc.OpenCC("tw2s")  # It doesn't know the characters of Taiwan.
    table = []
    for name, lang, text, _ in rows(HERE / "clips.tsv"):
        spoken = simplified.convert(text) if lang == "zh-TW" else text
        missing = [t for t in tokens(spoken) if t not in known]
        if missing:
            print(f"{name}: can't say {missing}")
        for sid in VOICES[lang]:
            how = so.GenerationConfig()
            how.sid = sid
            audio = tts.generate(spoken, how)
            assert len(audio.samples) > audio.sample_rate, f"{name}: no speech"
            assert RATE % audio.sample_rate == 0
            s, n = audio.samples, RATE // audio.sample_rate
            up = [a + (b - a) * i / n for a, b in zip(s, itertools.chain(s[1:], [0.0])) for i in range(n)]
            table.append(keep(out, name, lang, sid, up, missing))
    write(out / "list.tsv", table)


def say(out):
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    there = subprocess.run(["say", "-v", "?"], capture_output=True, text=True, check=True).stdout.splitlines()
    table = []
    for name, lang, text, _ in rows(HERE / "clips.tsv"):
        for who in ["Meijia", "Flo", "Reed", "Sandy"] if lang == "zh-TW" else ["Samantha", "Flo", "Reed"]:
            line = next(l for l in there if l.startswith(who + " ") and lang.replace("-", "_") in l)
            voice = line.split(lang.replace("-", "_"))[0].strip()
            wav = out / "say.wav"
            subprocess.run(["say", "-v", voice, "--data-format=LEI16@48000", "-o", wav, text], check=True)
            table.append(keep(out, name, lang, who, sound(wav).tolist(), []))
    write(out / "list.tsv", table)


def keep(out, name, lang, voice, samples, missing):
    samples = [0.0] * (RATE // 2) + samples + [0.0] * (3 * RATE)
    loud = [i for i, v in enumerate(samples) if abs(v) > LOUD]
    wav = f"{name}-{voice}.wav"
    with wave.open(str(out / wav), "wb") as w:
        w.setparams((1, 2, RATE, 0, "NONE", ""))
        w.writeframes(array.array("h", (int(max(-1, min(1, v)) * 32767) for v in samples)).tobytes())
    return wav, lang, name, f"{loud[0] / RATE:.2f}", f"{loud[-1] / RATE:.2f}", " ".join(missing)


def sound(path):
    import numpy as np
    with wave.open(str(path), "rb") as w:
        assert (w.getframerate(), w.getnchannels(), w.getsampwidth()) == (RATE, 1, 2), path
        return np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16).astype(np.float32) / 32768


# ---- a model, at the speed of talk ----

class XAsr:
    def __init__(self, d, threads):
        import sherpa_onnx as so
        f = lambda name: str(Path(d) / name)
        self.r = so.OnlineRecognizer.from_transducer(tokens=f("tokens.txt"), encoder=f("encoder.int8.onnx"), decoder=f("decoder.onnx"), joiner=f("joiner.int8.onnx"), num_threads=threads)

    def stream(self):
        return XAsrStream(self.r)


class XAsrStream:
    def __init__(self, r):
        self.r, self.s = r, r.create_stream()

    def hear(self, some):
        self.s.accept_waveform(RATE, some)
        while self.r.is_ready(self.s):
            self.r.decode_stream(self.s)
        return self.r.get_result(self.s)


class Qwen:
    def __init__(self, d, threads):
        import sherpa_onnx as so
        f = lambda name: str(Path(d) / name)
        # The defaults end a sentence after 128 tokens.
        self.r = so.OfflineRecognizer.from_qwen3_asr(conv_frontend=f("conv_frontend.onnx"), encoder=f("encoder.int8.onnx"), decoder=f("decoder.int8.onnx"), tokenizer=f("tokenizer"), num_threads=threads, max_new_tokens=256)

    def stream(self):
        return QwenStream(self.r)


class QwenStream:
    """Whole sentences only. This speech is clean: loudness tells their ends."""
    def __init__(self, r):
        self.r, self.text, self.held, self.talk, self.quiet = r, "", [], False, 0.0

    def hear(self, some):
        import numpy as np
        loud = float(np.abs(some).max()) > LOUD
        self.talk |= loud
        self.quiet = 0.0 if loud else self.quiet + len(some) / RATE
        self.held.append(some)
        if not self.talk:
            self.held = self.held[-3:]
        elif self.quiet >= PAUSE:
            s = self.r.create_stream()
            s.accept_waveform(RATE, np.concatenate(self.held))
            self.r.decode_stream(s)
            self.text += s.result.text
            self.held, self.talk = [], False
        return self.text


def play(model, clips, out, table, failed):
    """One side: its clips one after the other, 0.1 seconds at a time."""
    try:
        for wav, _, _, begin, end, *_ in clips:
            samples, stream = sound(Path(out) / wav), model.stream()
            start, busy, text, first, last = time.perf_counter(), 0.0, "", None, None
            for at in range(0, len(samples), RATE // 10):
                some = samples[at:at + RATE // 10]
                due = start + (at + len(some)) / RATE
                time.sleep(max(0.0, due - time.perf_counter()))
                t = time.perf_counter()
                now = stream.hear(some)
                busy += time.perf_counter() - t
                if tokens(now) != tokens(text):  # A mark that comes later doesn't count.
                    last = time.perf_counter() - start
                    first = first or last
                text = now
            when = ("none", "none") if last is None else (f"{first - float(begin):.2f}", f"{last - float(end):.2f}")
            table.append((wav, *when, f"{busy:.2f}", f"{len(samples) / RATE:.2f}", " ".join(text.split())))
    except BaseException as e:
        failed.append(e)


def peak_memory():
    if os.name != "nt":
        return "?"
    import ctypes
    from ctypes import wintypes as w
    fields = ["peak", "now", "a", "b", "c", "d", "e", "f"]
    M = type("M", (ctypes.Structure,), {"_fields_": [("cb", w.DWORD), ("faults", w.DWORD)] + [(n, ctypes.c_size_t) for n in fields]})
    m, k = M(), ctypes.windll.kernel32
    k.GetCurrentProcess.restype = w.HANDLE
    k.K32GetProcessMemoryInfo.argtypes = [w.HANDLE, ctypes.c_void_p, w.DWORD]
    ok = k.K32GetProcessMemoryInfo(k.GetCurrentProcess(), ctypes.byref(m), ctypes.sizeof(m))
    return f"{m.peak / 2**20:.0f} MB" if ok else "?"


def hear(kind, d, out, to):
    import opencc
    print(f"## {kind}\nmost memory before the model: {peak_memory()}  ")
    t = time.perf_counter()
    model = {"x-asr": XAsr, "qwen": Qwen}[kind](d, 2)
    print(f"loading: {time.perf_counter() - t:.1f} s, {os.cpu_count()} processors, memory then: {peak_memory()}  ")
    clips, table, failed = rows(Path(out) / "list.tsv"), [], []
    # Two sides talk at the same time, as in a call.
    sides = [threading.Thread(target=play, args=(model, clips[i::2], out, table, failed)) for i in (0, 1)]
    [s.start() for s in sides]
    [s.join() for s in sides]
    if failed:
        raise failed[0]
    taiwan = opencc.OpenCC("s2twp")
    write(to, sorted((*r[:5], taiwan.convert(r[5]), r[5]) for r in table))
    print(f"most memory: {peak_memory()}")


# ---- the counting ----

def tokens(text):
    """Each Chinese character, each word of others; without marks and case."""
    return re.findall(r"[a-z0-9]+|[\u3400-\u9fff]", unicodedata.normalize("NFKC", text).lower())


def has(text, term):
    """The term as whole words; "type script" is TypeScript, "storage" no RAG."""
    ts = tokens(text)
    for way in term.split("/"):
        want = "".join(tokens(way))
        for i in range(len(ts)):
            if any("".join(ts[i:j]) == want for j in range(i + 1, min(len(ts), i + len(want)) + 1)):
                return True
    return False


def errors(want, got):
    row = list(range(len(got) + 1))
    for i, a in enumerate(want, 1):
        last, row[0] = row[0], i
        for j, b in enumerate(got, 1):
            last, row[j] = row[j], min(row[j] + 1, row[j - 1] + 1, last + (a != b))
    return row[-1]


def judge(out, path, but=()):
    """For each sound: hits, terms, wrong tokens, tokens, first, late, computing,
    sound, terms missed. Without terms that weren't said, and those in `but`."""
    clips = {r[0]: r for r in rows(HERE / "clips.tsv")}
    said = {r[0]: r for r in rows(path)}
    result = {}
    for wav, _, name, _, _, *missing in rows(Path(out) / "list.tsv"):
        assert wav in said, f"{path} has nothing on {wav}"
        _, first, late, busy, secs, *text = said[wav]
        text, (_, _, want, terms) = "".join(text[:1]), clips[name]
        unsaid = set("".join(missing).split())
        terms = [t for t in terms.split(",") if not unsaid & set(tokens(t)) and (name, t) not in but]
        first, late = (float("inf") if v == "none" else float(v) for v in (first, late))
        missed = [t for t in terms if not has(text, t)]
        want = [t for t in tokens(want) if t not in unsaid]
        result[wav] = (len(terms) - len(missed), len(terms), errors(want, tokens(text)), len(want), first, late, float(busy), float(secs), missed)
    return result


def rate(judged, a, b):
    return 100 * sum(r[a] for r in judged) / max(1e-9, sum(r[b] for r in judged))


def part(judged, kind):
    return [r for w, r in judged.items() if w.startswith(kind)]


def spread(values):
    v = sorted(values)
    return f"half within {v[len(v) // 2]:.2f} s, 95% within {v[min(len(v) - 1, int(len(v) * 0.95))]:.2f} s, all within {v[-1]:.2f} s"


def report(out, *paths):
    judged = {Path(p).stem: judge(out, p) for p in paths}
    # Missed by all of them with every voice: perhaps it was said wrong.
    missed = {}
    for one in judged.values():
        for wav, r in one.items():
            for t in r[8]:
                key = (wav.rsplit("-", 1)[0], t)
                missed[key] = missed.get(key, 0) + 1
    voices = {}
    for wav in next(iter(judged.values())):
        voices[wav.rsplit("-", 1)[0]] = voices.get(wav.rsplit("-", 1)[0], 0) + 1
    doubt = [k for k, n in missed.items() if n == voices[k[0]] * len(judged)]
    print("terms missed by all with every voice, perhaps said wrong:", ", ".join(f"{n} {t}" for n, t in doubt) or "none")
    for path, (name, one) in zip(paths, judged.items()):
        sure = judge(out, path, doubt)
        print(f"\n## {name}\n| | terms right | of | without the doubtful | tokens wrong |\n|---|---|---|---|---|")
        for kind in ("plain", "mixed", "en", ""):
            p = part(one, kind)
            print(f"| {kind or 'all'} | {rate(p, 0, 1):.1f}% | {sum(r[1] for r in p)} | {rate(part(sure, kind), 0, 1):.1f}% | {rate(p, 2, 3):.1f}% |")
        for v in sorted({w.rsplit("-", 1)[1] for w in one}):
            p = [r for w, r in one.items() if w.endswith("-" + v)]
            print(f"| voice {v[:-4]} | {rate(p, 0, 1):.1f}% | {sum(r[1] for r in p)} | | {rate(p, 2, 3):.1f}% |")
        print(f"\nfirst word after the start of speech: {spread(r[4] for r in one.values())}  ")
        print(f"last word after the end of speech: {spread(r[5] for r in one.values())}  ")
        print(f"computing per second of sound: {rate(one.values(), 6, 7) / 100:.3f}  ")
        before_taiwan(out, path)
        count = {}
        for wav, r in one.items():
            for t in r[8]:
                count[t] = count.get(t, 0) + 1
        print("missed:", ", ".join(f"{t} {n}" for t, n in sorted(count.items(), key=lambda c: -c[1])))


def before_taiwan(out, path):
    """What the change to the characters of Taiwan costs."""
    try:
        import opencc
    except ImportError:
        return
    simplified = opencc.OpenCC("tw2s")
    clips = {r[0]: r[2] for r in rows(HERE / "clips.tsv")}
    names = {r[0]: r[2] for r in rows(Path(out) / "list.tsv")}
    wrong = total = 0
    for wav, *_, text, raw in rows(path):
        want = tokens(simplified.convert(clips[names[wav]]))
        wrong, total = wrong + errors(want, tokens(simplified.convert(raw))), total + len(want)
    print(f"tokens wrong if all is in simplified characters: {100 * wrong / total:.1f}%  ")


def score(out, base, to, but=""):
    but = {tuple(b.split(":", 1)) for b in but.split(",") if b}
    old, new = judge(out, base, but), judge(out, to, but)
    # How much of the difference is luck: the same with other picks of clips.
    # All voices of one text go together, as they fail together.
    groups = {}
    for w in new:
        groups.setdefault(w.rsplit("-", 1)[0], []).append(w)
    for kind in ("plain", "mixed", "en", ""):
        dice, names, by_luck = random.Random(1), [g for g in groups if g.startswith(kind)], []
        diff = lambda gs: (lambda wavs: rate([new[w] for w in wavs], 0, 1) - rate([old[w] for w in wavs], 0, 1))([w for g in gs for w in groups[g]])
        for _ in range(2000):
            by_luck.append(diff(dice.choices(names, k=len(names))))
        by_luck.sort()
        low, high, found = by_luck[49], by_luck[1949], diff(names)
        print(f"{kind or 'all'}, terms against base: {found:+.1f} points (95%: {low:+.1f} to {high:+.1f}): {verdict(low, high)}")
    return found


def verdict(low, high):
    """Whether it is at most ALLOWED points worse than the base."""
    return "good enough" if low >= -ALLOWED else "worse than allowed" if high < -ALLOWED else "can't tell"


def check():
    import tempfile
    assert tokens("我用 PostgreSQL，GitHub！") == ["我", "用", "postgresql", "github"]
    assert has("後端是 Postgre SQL。", "PostgreSQL") and has("A B test", "AB test") and has("ＫＰＩ", "KPI")
    assert has("記錄出貨記錄", "出貨紀錄/出貨記錄")
    assert not has("the storage", "RAG") and not has("", "RAG") and not has("資料", "資料庫")
    assert errors("abc", "abc") == 0 and errors("abc", "axcd") == 2 and errors("", "ab") == 2 and errors("ab", "") == 2
    with tempfile.TemporaryDirectory() as d:
        d, clips = Path(d), rows(HERE / "clips.tsv")
        for name, _, text, terms in clips:
            assert all(has(text, t) for t in terms.split(",")), name
        assert len({c[0] for c in clips}) == len(clips)
        wavs = [(f"{c[0]}-{v}.wav", c) for c in clips for v in VOICES[c[1]]]
        write(d / "list.tsv", [(w, c[1], c[0], 0.5, 2, "") for w, c in wavs])
        write(d / "good.tsv", [(w, 1, 1, 1, 5, c[2], c[2]) for w, c in wavs])
        write(d / "deaf.tsv", [(w, "none", "none", 1, 5, "", "") for w, c in wavs])
        poor = lambda c: re.sub("[A-Za-z]+", "啊", c[2])
        write(d / "poor.tsv", [(w, 1, 1, 1, 5, poor(c), poor(c)) for w, c in wavs])
        report(d, d / "good.tsv", d / "poor.tsv")
        good, bad = (score(d, d / "good.tsv", d / f"{n}.tsv") for n in ("good", "deaf"))
        assert (good, bad) == (0, -100)
        assert -100 < score(d, d / "good.tsv", d / "poor.tsv") < 0
        assert score(d, d / "good.tsv", d / "poor.tsv", ",".join(f"{c[0]}:{t}" for c in clips for t in c[3].split(",") if re.search("[A-Za-z]", t))) == 0
        assert [verdict(*r) for r in ((-5, 9), (-9, -5.1), (-9, 0))] == ["good enough", "worse than allowed", "can't tell"]
        # What wasn't said doesn't count.
        write(d / "list.tsv", [(w, c[1], c[0], 0.5, 2, "kubernetes") for w, c in wavs])
        assert sum(r[1] for r in judge(d, d / "good.tsv").values()) == sum(r[1] for r in judge(d, d / "poor.tsv").values()) == sum(len(c[3].split(",")) - ("Kubernetes" in c[3]) for _, c in wavs)
    print("\nthe counting is right")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    what = {"make": make, "hear": hear, "score": score, "say": say, "report": report, "check": check}
    if len(sys.argv) < 2 or sys.argv[1] not in what:
        sys.exit(__doc__)
    what[sys.argv[1]](*sys.argv[2:])
