"""Generate the adaptive orchestral score in `assets/music/` via FAL (ElevenLabs Music v2.5).

Usage:
    FAL_KEY=... python3 scripts/gen_music.py            # generate every missing cue
    FAL_KEY=... python3 scripts/gen_music.py war crisis # (re)generate named cues only
    python3 scripts/gen_music.py --encode-only          # re-encode cached raw mp3s

Raw generations are cached in `target/music_raw/<cue>.mp3` (gitignored); the shipped
assets are loudness-matched (-18 LUFS, -1.5 dBTP) Ogg Vorbis files plus a
`manifest.json` of durations that the in-game music director reads.

Every cue shares one "timeless grand strategy" palette: a live acoustic orchestra in a
concert hall (strings, harp, woodwinds, horns, low brass, timpani / frame drums), so the
director can crossfade between moods without the score changing rooms.
"""
import concurrent.futures as cf
import json
import os
import pathlib
import subprocess
import sys
import time
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
RAW = ROOT / "target" / "music_raw"
OUT = ROOT / "assets" / "music"
ENDPOINT = "elevenlabs/music/v2.5"

HALL = [
    "timeless grand strategy orchestral soundtrack",
    "live acoustic orchestra",
    "concert hall acoustics",
    "instrumental",
]
NO = ["vocals", "choir", "lyrics", "synth", "electronic", "edm", "guitar", "drum kit", "pop"]
NO_END = NO + ["fade out", "abrupt ending", "silence"]


def chunk(label, text, secs, styles, negative=NO_END, adherence=None):
    c = {
        "text": f"[{label}]\n{{{text}}}",
        "duration_ms": int(secs * 1000),
        "positive_styles": styles,
        "negative_styles": negative,
    }
    if adherence:
        c["context_adherence"] = adherence
    return c


# Each cue: (seed, [chunks]). Looping cues end by settling back into their opening
# material; the director also overlaps loop restarts with a crossfade.
CUES = {
    "title": (4301, [
        chunk("Dawn", "a lone French horn calls a noble, open theme in D major over hushed sustained "
              "strings and harp, like an old atlas unrolling", 24,
              HALL + ["D major", "68 bpm", "solo French horn", "hushed strings", "harp", "majestic"], NO),
        chunk("Unfolding", "violins and cellos take up the horn theme in warm counterpoint, woodwinds "
              "join, a gentle swell of possibility across continents and seas", 34,
              ["warm counterpoint", "woodwinds", "swelling strings", "cinematic", "noble"], adherence="high"),
        chunk("Overture", "full orchestra states the theme with dignified brass and soft timpani rolls, "
              "grand but unhurried", 22,
              ["full orchestra", "dignified brass", "soft timpani", "grand"], adherence="high"),
        chunk("Horizon", "the orchestra recedes to strings and harp, the horn echoes the opening call "
              "softly, poised and expectant", 18,
              ["strings and harp", "distant horn", "expectant", "seamless"], adherence="high"),
    ]),
    "peace_a": (4201, [
        chunk("Opening", "warm sustained cellos and violas in D Dorian with delicate harp arpeggios, "
              "serene and contemplative, gentle breathing motion", 24,
              HALL + ["D Dorian", "74 bpm", "warm cellos and violas", "gentle concert harp", "serene"],
              NO + ["drums", "percussion"]),
        chunk("Theme", "lyrical solo oboe and warm French horn trade a noble, unhurried melody over rich "
              "legato strings and harp, dignified expansion across a vast atlas", 34,
              ["lyrical oboe", "warm French horn", "legato strings", "noble"],
              NO_END + ["drums", "harsh brass"], "high"),
        chunk("Development", "clarinet and flute weave a gentle variation of the theme, violins shimmer "
              "softly above, rivers and trade routes flowing", 24,
              ["clarinet and flute", "shimmering violins", "flowing", "pastoral"],
              NO_END + ["drums"], "high"),
        chunk("Return", "woodwinds and horn gently recede into warm cello and viola harmonies with soft "
              "harp ripples, settling smoothly back to the opening pulse", 20,
              ["gentle resolution", "warm strings", "harp ripples", "seamless"],
              NO_END + ["drums"], "high"),
    ]),
    "peace_b": (4211, [
        chunk("Harvest", "light pizzicato strings and a pastoral solo clarinet in G major, a bright "
              "unhurried folk-like melody, fields and market towns", 24,
              HALL + ["G major", "84 bpm", "pizzicato strings", "pastoral clarinet", "bright", "gentle"],
              NO + ["drums"]),
        chunk("Commerce", "flutes and bassoon answer the clarinet, legato violins hum beneath, a sense "
              "of prosperous trade and busy harbours", 30,
              ["flute and bassoon", "legato violins", "prosperous", "lilting"],
              NO_END + ["drums"], "high"),
        chunk("Vista", "warm horns and full strings broaden the melody into a heartfelt, sunlit "
              "passage with soft harp glissandi", 24,
              ["warm horns", "full strings", "heartfelt", "sunlit"], NO_END + ["drums"], "high"),
        chunk("Evening", "the music thins back to pizzicato strings and clarinet, calm and content, "
              "flowing back to the opening", 20,
              ["pizzicato strings", "clarinet", "content", "seamless"], NO_END + ["drums"], "high"),
    ]),
    "tension": (4221, [
        chunk("Unease", "low sustained cellos and basses in A minor, muted French horns with a wary "
              "two-note motif, distant soft timpani rolls, borders bristling", 24,
              HALL + ["A minor", "88 bpm", "low sustained strings", "muted horns", "distant timpani",
                      "uneasy", "suspense"]),
        chunk("Intrigue", "pulsing col legno and spiccato violas create a nervous heartbeat, oboe sings "
              "an uncertain line, diplomats whisper", 30,
              ["spiccato violas", "nervous pulse", "uncertain oboe", "intrigue"], adherence="high"),
        chunk("Mobilisation", "low brass swells darkly, frame drum taps a slow march in the distance, "
              "the threat grows but does not break", 24,
              ["dark low brass", "distant frame drum", "brooding", "restrained"], adherence="high"),
        chunk("Standoff", "the brass withdraws to held tremolo strings and the wary horn motif, poised, "
              "returning to the opening unease", 20,
              ["tremolo strings", "wary horn", "suspended", "seamless"], adherence="high"),
    ]),
    "war": (4231, [
        chunk("March", "a determined martial theme in D minor: snare and frame drums keep a marching "
              "rhythm, cellos and basses drive an ostinato, horns call to arms", 24,
              HALL + ["D minor", "108 bpm", "military snare and frame drums", "driving low strings",
                      "heroic horns", "martial", "determined"]),
        chunk("Campaign", "trumpets and trombones state a bold war theme over galloping strings and "
              "timpani, armies on the move across open country", 30,
              ["bold trumpets and trombones", "galloping strings", "timpani", "heroic"], adherence="high"),
        chunk("Clash", "the orchestra surges with rolling timpani and slashing violins, brass and "
              "woodwinds exchange urgent figures, battle joined", 24,
              ["rolling timpani", "slashing violins", "urgent brass", "battle"], adherence="high"),
        chunk("Regroup", "brass falls back and the marching drums and low string ostinato carry on, "
              "steady and resolute, back into the march", 20,
              ["marching drums", "string ostinato", "resolute", "seamless"], adherence="high"),
    ]),
    "crisis": (4202, [
        chunk("Ostinato", "driving rhythmic cello and contrabass ostinato in D minor with deep timpani "
              "pulses and taut frame drums, tense and foreboding", 24,
              HALL + ["D minor", "118 bpm", "urgent low string ostinato", "timpani and military frame drums",
                      "dark French horns and trombones", "relentless", "foreboding"], NO),
        chunk("Coalition Assault", "dark French horns and low trombones enter with a grim minor-key brass "
              "motif over slashing violins and rolling timpani, intense siege pressure", 30,
              ["dark brass motif", "slashing violins", "rolling timpani", "urgent"], adherence="high"),
        chunk("Breach", "the full orchestra strains against itself, dissonant brass stabs and tremolo "
              "strings, walls under bombardment, desperate", 24,
              ["dissonant brass", "tremolo strings", "desperate", "dramatic"], adherence="high"),
        chunk("Pressure Loop", "brass sustains dark ominous chords as the driving low-string ostinato and "
              "military drums lock back into the opening groove without stopping", 20,
              ["driving ostinato", "ominous brass", "continuous momentum"], adherence="high"),
    ]),
    "supremacy": (4241, [
        chunk("Ascendancy", "a stately imperial theme in D major: full strings and horns over a "
              "measured processional of timpani, confident and grand", 24,
              HALL + ["D major", "92 bpm", "imperial", "full strings and horns", "processional timpani",
                      "majestic", "triumphant"]),
        chunk("Dominion", "trumpets and trombones proclaim a broad fanfare, cymbals and timpani "
              "punctuate, an empire spanning the map", 30,
              ["brass fanfare", "cymbals", "timpani", "grandiose", "victorious"], adherence="high"),
        chunk("Weight of Crowns", "a quieter noble passage for horns and low strings, the burden of "
              "power, then building again", 24,
              ["noble horns", "low strings", "reflective", "building"], adherence="high"),
        chunk("Procession", "the processional returns with strings and horns, steady and proud, "
              "flowing back to the opening", 20,
              ["processional", "proud", "strings and horns", "seamless"], adherence="high"),
    ]),
    "victory": (4251, [
        chunk("Triumph", "a radiant triumphant finale in D major: brass fanfare, soaring strings, "
              "ringing timpani and cymbals, the world won", 22,
              HALL + ["D major", "triumphant finale", "brass fanfare", "soaring strings", "timpani"], NO),
        chunk("Coda", "the theme broadens into a final noble tutti and resolves on a long, glowing "
              "major chord that rings out", 18,
              ["noble tutti", "final cadence", "resolution", "glowing"], NO, "high"),
    ]),
    "defeat": (4261, [
        chunk("Lament", "an elegiac solo cello in D minor over hushed low strings, a fallen realm, "
              "dignified grief", 22,
              HALL + ["D minor", "60 bpm", "elegiac solo cello", "hushed strings", "lament", "sorrowful"],
              NO + ["drums"]),
        chunk("Ashes", "a muted horn echoes the lament, strings descend slowly and the music resolves "
              "on a quiet, sombre chord that fades away", 20,
              ["muted horn", "descending strings", "sombre", "quiet ending"], NO + ["drums"], "high"),
    ]),
}

LOOPING = {"title", "peace_a", "peace_b", "tension", "war", "crisis", "supremacy"}


def fal_key():
    key = os.environ.get("FAL_KEY")
    if not key:
        sys.exit("FAL_KEY is not set")
    return key


def http_json(url, payload=None):
    headers = {"Authorization": f"Key {fal_key()}", "Content-Type": "application/json"}
    data = json.dumps(payload).encode() if payload is not None else None
    req = urllib.request.Request(url, data=data, headers=headers, method="POST" if data else "GET")
    with urllib.request.urlopen(req, timeout=180) as r:
        return json.loads(r.read().decode())


def generate(name):
    seed, chunks = CUES[name]
    args = {"composition_plan": {"chunks": chunks}, "seed": seed, "output_format": "mp3_48000_192"}
    sub = http_json(f"https://queue.fal.run/{ENDPOINT}", args)
    t0 = time.time()
    while True:
        st = http_json(sub["status_url"]).get("status")
        if st == "COMPLETED":
            break
        if st in ("FAILED", "CANCELLED") or time.time() - t0 > 900:
            raise RuntimeError(f"{name}: {st}")
        time.sleep(3)
    url = http_json(sub["response_url"])["audio"]["url"]
    RAW.mkdir(parents=True, exist_ok=True)
    path = RAW / f"{name}.mp3"
    with urllib.request.urlopen(url, timeout=300) as r:
        path.write_bytes(r.read())
    return path, round(time.time() - t0, 1)


def encode(name):
    src = RAW / f"{name}.mp3"
    dst = OUT / f"{name}.ogg"
    OUT.mkdir(parents=True, exist_ok=True)
    # Trim leading/trailing silence, then loudness-match the whole suite.
    trim = ("silenceremove=start_periods=1:start_threshold=-55dB,areverse,"
            "silenceremove=start_periods=1:start_threshold=-55dB,areverse")
    subprocess.run([
        "ffmpeg", "-y", "-loglevel", "error", "-i", str(src),
        "-af", f"{trim},loudnorm=I=-18:TP=-1.5:LRA=14",
        "-ar", "48000", "-ac", "2", "-c:a", "libvorbis", "-q:a", "4", str(dst),
    ], check=True)
    secs = float(subprocess.run(
        ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", str(dst)],
        check=True, capture_output=True, text=True).stdout.strip())
    return round(secs, 3)


def write_manifest():
    tracks = {}
    for name in CUES:
        dst = OUT / f"{name}.ogg"
        if dst.exists():
            secs = float(subprocess.run(
                ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", str(dst)],
                check=True, capture_output=True, text=True).stdout.strip())
            tracks[name] = {"file": dst.name, "secs": round(secs, 3), "loop": name in LOOPING}
    (OUT / "manifest.json").write_text(json.dumps({"tracks": tracks}, indent=2) + "\n")


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    names = args or list(CUES)
    if "--encode-only" not in sys.argv:
        todo = [n for n in names if args or not (RAW / f"{n}.mp3").exists()]
        with cf.ThreadPoolExecutor(max_workers=5) as ex:
            futs = {ex.submit(generate, n): n for n in todo}
            for f in cf.as_completed(futs):
                try:
                    path, secs = f.result()
                    print(f"generated {futs[f]} in {secs}s -> {path}", flush=True)
                except Exception as e:  # keep going; report at the end
                    print(f"FAILED {futs[f]}: {e}", flush=True)
    for n in names:
        if (RAW / f"{n}.mp3").exists():
            print(f"encoded {n}: {encode(n)}s", flush=True)
    write_manifest()


if __name__ == "__main__":
    main()
