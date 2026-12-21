#!/usr/bin/env python3
"""Make the audio of the listening and utterance rows once, with Cloud Text-to-Speech.

    TTS_GCLOUD_ACCOUNT=<account> tools/tts_generate.py [--dry-run] [--limit N] [--only ID ...]

Reads the served rows (output/new_level/curated/<dataset>.json, written by
curate_new_level_set or tools/publish_snapshot.sh), builds each row's speech script with
tools/tts_common.py, and makes an MP3 only for rows whose script has no file yet:

1. every line is synthesized once (output/tts/segments/ keeps them, keyed by voice and text);
2. the lines are joined with pauses into one MP3 (ffmpeg);
3. the new files are uploaded to gs://$TTS_BUCKET/audio/v<version>/ with a year-long cache;
4. curation/audio_manifest.json records id -> hash, file and length.

A row whose script is unchanged is skipped, so running this again costs nothing. After it,
run tools/publish_snapshot.sh: it puts the audio URL on each row whose file matches its
current text. Uses Chirp 3 HD voices (1M characters a month free; the whole set is about
134k characters).
"""

import argparse
import concurrent.futures
import base64
import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import tts_common as tts  # noqa: E402

DATASET = os.environ.get("NEW_LEVEL_DATASET", "new_level_20260529_balanced10x")
CURATED = f"output/new_level/curated/{DATASET}.json"
PROJECT = os.environ.get("TTS_PROJECT", "argon-depth-446413-t0")
BUCKET = os.environ.get("TTS_BUCKET", "jlpt-howlrs-audio")
WORK = "output/tts"
SAMPLE_RATE = 24000
CACHE_CONTROL = "public, max-age=31536000, immutable"
ENDPOINT = "https://texttospeech.googleapis.com/v1/text:synthesize"


def access_token(account):
    return subprocess.check_output(
        ["gcloud", "auth", "print-access-token", f"--account={account}"], text=True
    ).strip()


def segment_path(voice, text):
    key = hashlib.sha256(f"{voice}\n{text}".encode()).hexdigest()[:24]
    return os.path.join(WORK, "segments", f"{key}.wav")


def synthesize(voice, text, token):
    """LINEAR16 WAV for one line; retried on quota and server errors."""
    body = json.dumps({
        "input": {"text": text},
        "voice": {"languageCode": tts.LANGUAGE, "name": voice},
        "audioConfig": {"audioEncoding": "LINEAR16", "sampleRateHertz": SAMPLE_RATE},
    }).encode()
    for attempt in range(6):
        request = urllib.request.Request(ENDPOINT, data=body, headers={
            "Authorization": f"Bearer {token}",
            "x-goog-user-project": PROJECT,
            "Content-Type": "application/json; charset=utf-8",
        })
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                return base64.b64decode(json.load(response)["audioContent"])
        except urllib.error.HTTPError as error:
            if error.code in (429, 500, 502, 503, 504) and attempt < 5:
                time.sleep(2 ** attempt)
                continue
            raise RuntimeError(f"{error.code} for {voice}: {text[:40]} / {error.read()[:300]!r}")
        except (urllib.error.URLError, TimeoutError):
            if attempt < 5:
                time.sleep(2 ** attempt)
                continue
            raise
    raise RuntimeError("unreachable")


def ensure_segment(voice, text, token):
    path = segment_path(voice, text)
    if not os.path.exists(path):
        audio = synthesize(voice, text, token)
        tmp = path + ".tmp"
        with open(tmp, "wb") as out:
            out.write(audio)
        os.replace(tmp, path)
    return path


def silence_path(seconds):
    path = os.path.join(WORK, "silence", f"{int(seconds * 1000)}ms.wav")
    if not os.path.exists(path):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        subprocess.run([
            "ffmpeg", "-loglevel", "error", "-y", "-f", "lavfi",
            "-i", f"anullsrc=r={SAMPLE_RATE}:cl=mono", "-t", f"{seconds}",
            "-c:a", "pcm_s16le", path,
        ], check=True)
    return path


def render(steps, out_path):
    """Join the lines and pauses into one MP3."""
    listing = out_path + ".txt"
    with open(listing, "w") as out:
        for step in steps:
            part = silence_path(step["pause"]) if "pause" in step else segment_path(step["voice"], step["text"])
            out.write(f"file '{os.path.abspath(part)}'\n")
    subprocess.run([
        "ffmpeg", "-loglevel", "error", "-y", "-f", "concat", "-safe", "0", "-i", listing,
        "-ac", "1", "-ar", str(SAMPLE_RATE), "-codec:a", "libmp3lame", "-b:a", "48k", out_path,
    ], check=True)
    os.remove(listing)
    seconds = float(subprocess.check_output([
        "ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", out_path,
    ], text=True).strip())
    return round(seconds, 1)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--dry-run", action="store_true", help="count what would be made, call nothing")
    parser.add_argument("--limit", type=int, default=0, help="make at most N rows")
    parser.add_argument("--only", nargs="*", default=[], help="row ids (with or without the dataset prefix)")
    parser.add_argument("--workers", type=int, default=8)
    args = parser.parse_args()

    if not os.path.exists(CURATED):
        sys.exit(f"{CURATED} not found; run tools/publish_snapshot.sh (or curate_new_level_set) first")
    rows = [row for row in json.load(open(CURATED)) if tts.is_speech_row(row)]
    manifest = tts.load_manifest()
    manifest["base_url"] = f"https://storage.googleapis.com/{BUCKET}/"
    entries = manifest.setdefault("rows", {})

    todo = []
    for row in rows:
        if args.only and not any(row["id"] == i or tts.short_id(row["id"]) == i for i in args.only):
            continue
        steps = tts.speech_script(row)
        if not steps:
            continue
        digest = tts.script_hash(steps)
        if entries.get(row["id"], {}).get("hash") == digest:
            continue
        todo.append((row, steps, digest))
    if args.limit:
        todo = todo[: args.limit]

    lines = {(s["voice"], s["text"]) for _, steps, _ in todo for s in steps if "text" in s}
    missing = [line for line in lines if not os.path.exists(segment_path(*line))]
    print(f"speech rows: {len(rows)}, up to date: {len(rows) - len(todo)}, to make: {len(todo)}")
    print(f"lines to synthesize: {len(missing)} ({sum(len(t) for _, t in missing)} characters)")
    if args.dry_run or not todo:
        return

    account = os.environ.get("TTS_GCLOUD_ACCOUNT")
    if not account:
        sys.exit("set TTS_GCLOUD_ACCOUNT to an account that can use Text-to-Speech in " + PROJECT)
    token = access_token(account)
    os.makedirs(os.path.join(WORK, "segments"), exist_ok=True)

    done = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as pool:
        futures = [pool.submit(ensure_segment, voice, text, token) for voice, text in missing]
        for future in concurrent.futures.as_completed(futures):
            future.result()
            done += 1
            if done % 200 == 0:
                print(f"  synthesized {done}/{len(missing)}")

    version_dir = f"audio/v{tts.SCRIPT_VERSION}"
    upload_root = os.path.join(WORK, "upload")
    shutil.rmtree(upload_root, ignore_errors=True)
    os.makedirs(os.path.join(upload_root, version_dir))
    made = {}
    for row, steps, digest in todo:
        name = f"{version_dir}/{tts.short_id(row['id'])}-{digest}.mp3"
        seconds = render(steps, os.path.join(upload_root, name))
        made[row["id"]] = {"hash": digest, "file": name, "seconds": seconds}
    print(f"rendered {len(made)} files, {sum(m['seconds'] for m in made.values()) / 60:.1f} minutes of audio")

    subprocess.run([
        "gcloud", "storage", "cp", "--recursive", f"--account={account}", f"--project={PROJECT}",
        f"--cache-control={CACHE_CONTROL}", "--content-type=audio/mpeg",
        os.path.join(upload_root, "audio"), f"gs://{BUCKET}/",
    ], check=True)

    entries.update(made)
    served = {row["id"] for row in rows}
    manifest["rows"] = {key: entries[key] for key in sorted(entries) if key in served}
    manifest["note"] = (
        "聴解・発話の音声。tools/tts_generate.py が文面と声から作り、hash は tools/tts_common.py の "
        "speech_script の結果。文面が変わった行は hash が合わなくなり、作り直すまで音声なしで配信される。"
    )
    with open(tts.MANIFEST, "w") as out:
        json.dump(manifest, out, ensure_ascii=False, indent=1, sort_keys=True)
        out.write("\n")
    print(f"uploaded and recorded {len(made)} files in {tts.MANIFEST}")


if __name__ == "__main__":
    main()
