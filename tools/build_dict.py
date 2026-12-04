#!/usr/bin/env python3
"""Converts a WordNet database (WNDB format) into WinDict's compact dictionary.

Usage: python tools/build_dict.py <wordnet dir> data/english.wdict

The WNDB files of Open English WordNet ship in NLTK's `english_wordnet`
package: https://raw.githubusercontent.com/nltk/nltk_data/gh-pages/packages/corpora/english_wordnet.zip

The file format is described in `wdict.py`, which writes it.
"""

import re
import sys
from pathlib import Path

from wdict import add_spellings, new_entry, write

POS_FILES = {"n": "noun", "v": "verb", "a": "adj", "r": "adv"}
MAX_SENSES = 8
INFO = {
    "language": "en",
    "name": "Open English WordNet",
    "link": "https://en-word.net/lemma/{}",
}


def clean_lemma(word):
    return re.sub(r"\((a|p|ip)\)$", "", word).replace("_", " ")


def parse_gloss(gloss):
    """A gloss's definition and examples: the examples are quoted after it,
    each after a semicolon, so a quote inside the definition ("the letter
    "a" written twice") is part of it."""
    gloss = gloss.strip()
    start = re.search(r'(?:^|;)\s*"', gloss)
    if start is None:
        return gloss, []
    examples = [e.strip() for e in re.findall(r'"([^"]+)"', gloss[start.start():]) if e.strip()]
    definition = gloss[:start.start()].strip().rstrip(";").strip()
    return definition or gloss, examples


def ends_in_consonant_y(word):
    return len(word) > 2 and word[-1] == "y" and word[-2] not in "aeiou"


def doubles(word):
    """Whether `word` doubles its last letter before a suffix ("hop" → "hopping")."""
    return (len(word) >= 3 and word[-1] not in "aeiouwxy" and word[-2] in "aeiou"
            and word[-3] not in "aeiou")


def syllables(word):
    return len(re.findall(r"[aeiouy]+", word))


def suffixed(word, *suffixes):
    """`word` with each suffix, its last letter doubled if it doubles. A word
    of one syllable always does ("hopping"); one of more does when the stress
    is on its last syllable ("admitting", not "visitting"), which spelling
    doesn't tell, so it gets both."""
    if not doubles(word):
        return [[word + s for s in suffixes]]
    doubled = [word + word[-1] + s for s in suffixes]
    return [doubled] if syllables(word) == 1 else [[word + s for s in suffixes], doubled]


def s_form(word):
    """A noun's plural or a verb's third person: "box" → "boxes", "city" → "cities"."""
    if word.endswith(("s", "x", "z", "ch", "sh")):
        return word + "es"
    if ends_in_consonant_y(word):
        return word[:-1] + "ies"
    return word + "s"


def noun_forms(word):
    forms = [s_form(word)]
    if word.endswith("man"):
        forms.append(word[:-3] + "men")
    return forms


def verb_forms(word):
    if doubles(word):
        return [s_form(word)] + [f for forms in suffixed(word, "ed", "ing") for f in forms]
    if word.endswith("e"):
        past = word + "d"
    elif ends_in_consonant_y(word):
        past = word[:-1] + "ied"
    else:
        past = word + "ed"
    if word.endswith("ie"):
        gerund = word[:-2] + "ying"
    elif word.endswith("e") and not word.endswith(("ee", "ye", "oe")):
        gerund = word[:-1] + "ing"
    else:
        gerund = word + "ing"
    return [s_form(word), past, gerund]


def adjective_forms(word):
    if doubles(word):
        return [f for forms in suffixed(word, "er", "est") for f in forms]
    if word.endswith("e"):
        return [word + "r", word + "st"]
    if ends_in_consonant_y(word):
        return [word[:-1] + "ier", word[:-1] + "iest"]
    return [word + "er", word + "est"]


def inflections(key, pos):
    """The regular inflections of `key` as part of speech `pos`. Irregular
    ones ("ran", "geese") come from WordNet's exception lists instead. Phrases
    inflect their head: a noun's last word ("ice creams"), a verb's first
    ("looking up"). Some forms don't exist ("runned"), but nobody types them."""
    words = key.split(" ")
    if pos == "n":
        i, rules = len(words) - 1, noun_forms
    elif pos == "v":
        i, rules = 0, verb_forms
    elif pos == "a" and len(words) == 1:
        i, rules = 0, adjective_forms
    else:
        return []
    if not (words[i].isalpha() and len(words[i]) >= 2):
        return []
    return [" ".join(words[:i] + [form] + words[i + 1:]) for form in rules(words[i])]


def main(root, out):
    root = Path(root)
    synsets = []  # (lemmas, definition, examples)
    ids = {}  # (pos, offset) -> id
    pointers = []  # antonyms: (synset id, lemma index, (pos, offset), their lemma index)
    for pos, name in POS_FILES.items():
        with (root / f"data.{name}").open(encoding="utf-8") as lines:
            lines = list(lines)
        for line in lines:
            if not line[:1].isdigit():
                continue
            head, _, gloss = line.partition(" | ")
            fields = head.split()
            count = int(fields[3], 16)
            lemmas = [clean_lemma(fields[4 + 2 * i]) for i in range(count)]
            rest = fields[4 + 2 * count:]
            for i in range(int(rest[0])):
                symbol, offset, target_pos, source_target = rest[1 + 4 * i:5 + 4 * i]
                # A pointer between synsets ("0000") rather than between two
                # of their words names no word to be the opposite of.
                if symbol == "!" and source_target != "0000":
                    # Satellite adjectives (s) are in data.adj too.
                    target_pos = "a" if target_pos == "s" else target_pos
                    pointers.append((len(synsets), int(source_target[:2], 16) - 1,
                                     (target_pos, offset), int(source_target[2:], 16) - 1))
            ids[(pos, fields[0])] = len(synsets)
            synsets.append((lemmas, *parse_gloss(gloss)))

    antonyms = [[[] for _ in s[0]] for s in synsets]  # per synset, per lemma
    for synset, lemma, target, target_lemma in pointers:
        word = synsets[ids[target]][0][target_lemma]
        if word not in antonyms[synset][lemma]:
            antonyms[synset][lemma].append(word)

    entries = {}  # key -> {"display", "redirects", "pos": [(pos, total senses, [ids])]}
    for pos, name in POS_FILES.items():
        with (root / f"index.{name}").open(encoding="utf-8") as lines:
            lines = list(lines)
        for line in lines:
            if line.startswith(" ") or not line.strip():
                continue
            fields = line.split()
            key = fields[0].replace("_", " ")
            offsets = fields[6 + int(fields[3]):]
            sense_ids = [ids[(pos, o)] for o in offsets[:MAX_SENSES]]
            entry = entries.setdefault(key, new_entry())
            entry["forms"] += [l for i in sense_ids for l in synsets[i][0] if l.lower() == key]
            entry["pos"].append((pos, len(offsets), sense_ids))

    # Keep the lowercase form unless the word only appears capitalised ("Paris").
    for key, entry in entries.items():
        entry["display"] = key if key in entry["forms"] or not entry["forms"] else entry["forms"][0]

    for name in POS_FILES.values():
        with (root / f"{name}.exc").open(encoding="utf-8") as lines:
            lines = list(lines)
        for line in lines:
            words = [w.replace("_", " ") for w in line.split()]
            if not words:
                continue
            form, bases = words[0], [b for b in words[1:] if b in entries and b != words[0]]
            if not bases:
                continue
            entry = entries.setdefault(form, new_entry())
            entry["redirects"] += [b for b in bases if b not in entry["redirects"]]

    # Regular inflections, for the words that aren't words of their own: a
    # form of several words points at the one with the most senses first.
    bases = {}  # form -> [(senses, base)]
    for key, entry in list(entries.items()):
        if entry["display"] != key:
            continue  # only capitalised ("Paris")
        senses = sum(total for _, total, _ in entry["pos"])
        for pos, _, _ in entry["pos"]:
            for form in inflections(key, pos):
                if form != key and (senses, key) not in bases.setdefault(form, []):
                    bases[form].append((senses, key))
    for form, found in bases.items():
        entry = entries.setdefault(form, new_entry())
        if entry["pos"]:
            continue
        # "hoping" is from "hope", not "hop", which doubles its last letter.
        keys = {b for _, b in found}
        found.sort(key=lambda b: (doubles(b[1]) and b[1] + "e" in keys, -b[0]))
        entry["redirects"] += [b for _, b in found if b not in entry["redirects"]]

    add_spellings(entries)
    write(out, entries, synsets, antonyms, INFO)


if __name__ == "__main__":
    main(*sys.argv[1:])
