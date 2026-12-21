"""What a listening or utterance row says aloud, and with which voice.

Shared by tools/tts_generate.py (which synthesizes the audio once) and
tools/publish_snapshot.sh (which attaches the audio URL to the served rows). Both compute
the same speech script and hash from a row, so an audio file belongs to exactly the text
and voices it was made from: when an override changes the row, the hash changes and the
row has no audio until tts_generate.py makes a new file.
"""

import hashlib
import json
import os
import re

# Categories whose content is heard in the real test.
LISTENING = {"課題理解", "ポイント理解", "概要理解"}
UTTERANCE = {"発話表現", "即時応答"}
SPEECH_CATEGORIES = LISTENING | UTTERANCE

# Bump when the way a script is built or rendered changes; every row then gets a new file.
SCRIPT_VERSION = 1

LANGUAGE = "ja-JP"
NARRATOR = "ja-JP-Chirp3-HD-Erinome"
MALE_VOICES = ["ja-JP-Chirp3-HD-Iapetus", "ja-JP-Chirp3-HD-Schedar", "ja-JP-Chirp3-HD-Achird"]
FEMALE_VOICES = ["ja-JP-Chirp3-HD-Sulafat", "ja-JP-Chirp3-HD-Despina", "ja-JP-Chirp3-HD-Vindemiatrix"]

# Pauses in seconds.
PAUSE_LINE = 0.5
PAUSE_BEFORE_QUESTION = 0.9
PAUSE_BLANK = 0.7

MANIFEST = "curation/audio_manifest.json"

# Labels that introduce narration rather than a speaker.
NARRATION_LABELS = {"状況", "場面", "質問", "説明", "ナレーション", "問題", "設問"}
LABEL = re.compile(r"^\s*([^\n：:「」]{1,10})[：:]\s*(.*)$")
BLANK = re.compile(r"（[\s\u3000]*）|\([\s\u3000]*\)|＿{2,}|_{2,}")
MARKUP = re.compile(r"</?u>|[【】]")
# Headings the generator left before a scene description; the scene is read, the heading not.
HEADING = re.compile(r"^\s*【(?:状況|場面|状況説明|会話|会話台本)】\s*")
# A memo for the learner to fill in is read on the page, not heard: reading stops there.
MEMO = re.compile(r"^\s*【メモ】")
SPACES = re.compile(r"[ \u3000\t]+")


def is_speech_row(row):
    return row.get("category_name") in SPEECH_CATEGORIES


def clean(text):
    """Text as it should be read: no markup, no word spacing (N5/N4 rows space their words)."""
    return SPACES.sub("", MARKUP.sub("", text)).strip()


def gender_of(label):
    if "男" in label:
        return "M"
    if "女" in label:
        return "F"
    return None


def split_line(line):
    """(speaker label or None, content) for one line of a script."""
    match = LABEL.match(line)
    if not match:
        return None, line
    label, content = match.group(1).strip(), match.group(2)
    if label in NARRATION_LABELS:
        return None, content
    return label, content


def lines_of(text):
    """The lines that are heard: no scene headings, nothing from a memo on."""
    out = []
    for line in (text or "").splitlines():
        if MEMO.match(line):
            break
        line = HEADING.sub("", line)
        if line.strip():
            out.append(line)
    return out


def raw_lines(row):
    """(label, content, is_question) for everything the row says, in order.

    The passage and each sub question's own passage are the script; each sub question's
    stem is read last, as the question. The instruction and the options are not read."""
    out = []
    for line in lines_of(row.get("prerequisites")):
        out.append((*split_line(line), False))
    for sub in row.get("sub_questions", []):
        for line in lines_of(sub.get("prerequisites")):
            out.append((*split_line(line), False))
        stem_lines = lines_of(sub.get("sentence"))
        for index, line in enumerate(stem_lines):
            label, content = split_line(line)
            # A one-line stem without a speaker is the question; a dialogue in the stem
            # (即時応答) is read like the script.
            out.append((label, content, label is None and len(stem_lines) == 1 and index == 0))
    return out


def assign_voices(labels):
    """Voice per speaker label, stable within the row: men and women by the label, the rest
    alternating so that two speakers never share a voice."""
    voices, used = {}, {"M": 0, "F": 0}
    pools = {"M": MALE_VOICES, "F": FEMALE_VOICES}
    unknown = []
    for label in labels:
        gender = gender_of(label)
        if gender is None:
            unknown.append(label)
            continue
        voices[label] = pools[gender][used[gender] % len(pools[gender])]
        used[gender] += 1
    for label in unknown:
        gender = "M" if used["M"] <= used["F"] else "F"
        voices[label] = pools[gender][used[gender] % len(pools[gender])]
        used[gender] += 1
    return voices


def speech_script(row):
    """The row as a list of steps: {"voice", "text"} to synthesize, or {"pause": seconds}.

    Returns [] for a row that is not read aloud or has nothing to read."""
    if not is_speech_row(row):
        return []
    lines = raw_lines(row)
    labels = []
    for label, _, _ in lines:
        if label is not None and label not in labels:
            labels.append(label)
    voices = assign_voices(labels)

    steps = []
    for label, content, is_question in lines:
        voice = voices.get(label, NARRATOR)
        parts = [clean(part) for part in BLANK.split(content)]
        if not any(parts):
            continue  # a line that is only a blank, such as 「女：（　　）」
        if steps:
            steps.append({"pause": PAUSE_BEFORE_QUESTION if is_question else PAUSE_LINE})
        for index, part in enumerate(parts):
            if index:
                steps.append({"pause": PAUSE_BLANK})
            if part and re.search(r"[\w\u3040-\u30ff\u4e00-\u9fff]", part):
                steps.append({"voice": voice, "text": part})
    while steps and "pause" in steps[-1]:
        steps.pop()
    return steps if any("text" in step for step in steps) else []


def script_hash(steps):
    payload = json.dumps({"version": SCRIPT_VERSION, "language": LANGUAGE, "steps": steps},
                         ensure_ascii=False, sort_keys=True)
    return hashlib.sha256(payload.encode()).hexdigest()[:16]


def short_id(row_id):
    """File-name part of a row id: the dataset prefix is the same for every row."""
    return row_id.split("__", 1)[1] if "__" in row_id else row_id


def load_manifest(path=MANIFEST):
    if not os.path.exists(path):
        return {"base_url": "", "rows": {}}
    return json.load(open(path))


def audio_url(row, manifest):
    """The URL of the row's audio when the manifest has a file for its current text."""
    steps = speech_script(row)
    if not steps:
        return None
    entry = manifest.get("rows", {}).get(row["id"])
    if not entry or entry.get("hash") != script_hash(steps):
        return None
    return manifest["base_url"] + entry["file"]
