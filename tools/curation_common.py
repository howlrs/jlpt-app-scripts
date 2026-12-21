"""What review.py and agy_generate.py share with the curation binary.

The trusted generators are defined once, in curation/trusted_generators.txt (one name per
line). `CURATE_TRUSTED_GENERATORS` (comma separated) overrides it for one run, exactly as
it does for `curate_new_level_set`, which reads the same file.
"""

import json
import os

TRUSTED_FILE = "curation/trusted_generators.txt"
DEFAULT_TRUSTED = ("gemini-3.5-flash",)
REVIEWED = "curation/new_level_reviewed.json"

# Judge and generator names start with the model family. A name outside this list is
# refused, so "same family as the generator" can always be decided.
FAMILIES = {
    "claude": "anthropic",
    "gemini": "google",
    "agy": "google",
    "gpt": "openai",
    "codex": "openai",
}


def trusted_generators():
    env = os.environ.get("CURATE_TRUSTED_GENERATORS", "").strip()
    if env:
        names = env.split(",")
    elif os.path.exists(TRUSTED_FILE):
        names = open(TRUSTED_FILE).read().splitlines()
    else:
        names = DEFAULT_TRUSTED
    return {name.strip() for name in names if name.strip()}


def approved_ids(path=REVIEWED):
    if not os.path.exists(path):
        return set()
    return set(json.load(open(path)).get("approved", []))


def is_vetted(row, trusted, approved):
    """A row is served without further review when its generator is trusted or a review approved it."""
    return row.get("generated_by") in trusted or row.get("id") in approved


def family(name):
    """Model family of a judge or generator name ('claude-opus' -> 'anthropic'), or None."""
    return FAMILIES.get((name or "").split("-")[0].lower())
