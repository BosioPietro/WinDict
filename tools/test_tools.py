"""Tests for the scripts in tools/, with nothing but the standard library.

Usage: python -m unittest discover -s tools
"""

import contextlib
import io
import json
import os
import struct
import tempfile
import unittest
import zlib
from pathlib import Path
from unittest import mock

import build_dict
import build_wiktionary
import check_imports
import wdict


def quietly(f, *args):
    """`f(*args)`, with what it prints kept out of the test's output."""
    with contextlib.redirect_stdout(io.StringIO()):
        return f(*args)


# ---------------------------------------------------------------------------
# check_imports.py

SECTION_RVA = 0x1000
SECTION_RAW = 0x200


def executable(imports=(), delayed=(), flags=0x800, load_config=True, config_size=0x60,
               magic=0x20B, directories=16, import_rva=None):
    """A 64-bit executable that's only headers and one section, holding the
    import and delay-load descriptors, the load config and the DLLs' names."""
    imports_at = 0
    delayed_at = imports_at + 20 * (len(imports) + 1)
    config_at = delayed_at + 32 * (len(delayed) + 1)
    names_at = config_at + 0x60
    body = bytearray(names_at)
    for at, size, name_field, dlls in [(imports_at, 20, 12, imports), (delayed_at, 32, 4, delayed)]:
        for i, dll in enumerate(dlls):
            struct.pack_into("<I", body, at + size * i + name_field, SECTION_RVA + len(body))
            body += dll.encode("ascii") + b"\0"
    struct.pack_into("<I", body, config_at, config_size)
    struct.pack_into("<H", body, config_at + check_imports.DEPENDENT_LOAD_FLAGS, flags)

    data = bytearray(SECTION_RAW)
    data[:2] = b"MZ"
    pe = 0x40
    struct.pack_into("<I", data, 0x3C, pe)
    data[pe:pe + 4] = b"PE\0\0"
    optional_size = 112 + 8 * directories
    struct.pack_into("<HH", data, pe + 4, 0x8664, 1)
    struct.pack_into("<H", data, pe + 20, optional_size)
    optional = pe + 24
    struct.pack_into("<H", data, optional, magic)
    struct.pack_into("<I", data, optional + 108, directories)

    def directory(index, rva):
        if index < directories:
            struct.pack_into("<II", data, optional + 112 + 8 * index, rva, 0)

    if imports or import_rva is not None:
        directory(check_imports.IMPORT, import_rva or SECTION_RVA + imports_at)
    if delayed:
        directory(check_imports.DELAY_IMPORT, SECTION_RVA + delayed_at)
    if load_config:
        directory(check_imports.LOAD_CONFIG, SECTION_RVA + config_at)
    section = optional + optional_size
    data[section:section + 8] = b".rdata\0\0"
    struct.pack_into("<IIII", data, section + 8, len(body), SECTION_RVA, len(body), SECTION_RAW)
    return bytes(data + body)


class CheckImportsTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)

    def file(self, data, name="app.exe"):
        path = os.path.join(self.dir.name, name)
        with open(path, "wb") as f:
            f.write(data)
        return path

    def test_reads_imports_and_delay_loaded_imports(self):
        path = self.file(executable(["KERNEL32.dll", "USER32.dll"], ["COMCTL32.dll"]))
        self.assertEqual(check_imports.read(path),
                         (["KERNEL32.dll", "USER32.dll", "COMCTL32.dll"], 0x800))
        self.assertEqual(check_imports.problems(path), [])

    def test_wants_dlls_from_system32_only(self):
        path = self.file(executable(["KERNEL32.dll"], flags=0))
        self.assertEqual(check_imports.problems(path), ["DependentLoadFlags is 0, not 0x800"])
        path = self.file(executable(["KERNEL32.dll"], flags=0x900))
        self.assertEqual(check_imports.problems(path), ["DependentLoadFlags is 2304, not 0x800"])

    def test_no_load_config_has_no_flags(self):
        path = self.file(executable(["KERNEL32.dll"], load_config=False))
        self.assertEqual(check_imports.read(path)[1], None)
        self.assertEqual(check_imports.problems(path), ["DependentLoadFlags is None, not 0x800"])
        # One too old to have the field.
        path = self.file(executable(["KERNEL32.dll"], config_size=check_imports.DEPENDENT_LOAD_FLAGS))
        self.assertEqual(check_imports.read(path)[1], None)
        # Too few data directories to name it.
        path = self.file(executable(["KERNEL32.dll"], directories=check_imports.LOAD_CONFIG))
        self.assertEqual(check_imports.read(path), (["KERNEL32.dll"], None))

    def test_rejects_the_c_runtime(self):
        path = self.file(executable(
            ["KERNEL32.dll", "VCRUNTIME140.dll", "api-ms-win-crt-runtime-l1-1-0.dll"],
            ["msvcp140.dll"]))
        self.assertEqual(check_imports.problems(path), [
            "imports the C runtime: VCRUNTIME140.dll, api-ms-win-crt-runtime-l1-1-0.dll, msvcp140.dll"])
        # Only the runtime's own names: these merely look like them.
        path = self.file(executable(["api-ms-win-core-synch-l1-2-0.dll", "msvcrt.dll"]))
        self.assertEqual(check_imports.problems(path), [])

    def test_no_imports(self):
        path = self.file(executable())
        self.assertEqual(check_imports.read(path), ([], 0x800))

    def test_rejects_what_isnt_a_64_bit_executable(self):
        cases = [
            (b"MZ" + bytes(0x3E) + b"NE\0\0" + bytes(64), ValueError),
            (executable(["KERNEL32.dll"], magic=0x10B), ValueError),
            (executable(import_rva=0x9000), ValueError),  # outside its sections
            (b"MZ", struct.error),  # cut short
            (executable(["KERNEL32.dll"])[:0x100], struct.error),
        ]
        for data, error in cases:
            with self.subTest(data=data[:8]), self.assertRaises(error):
                check_imports.read(self.file(data))

    def test_main_exits_with_1_for_any_problem(self):
        good = self.file(executable(["KERNEL32.dll"]), "good.exe")
        crt = self.file(executable(["VCRUNTIME140.dll"]), "crt.exe")
        text = self.file(b"hello", "text.exe")
        missing = os.path.join(self.dir.name, "missing.exe")
        self.assertEqual(quietly(check_imports.main, [good]), 0)
        for bad in [crt, text, missing]:
            with self.subTest(bad=bad):
                out = io.StringIO()
                with contextlib.redirect_stdout(out):
                    self.assertEqual(check_imports.main([good, bad]), 1)
                self.assertIn(f"{good}: ok", out.getvalue())
                self.assertIn(f"{bad}: ", out.getvalue())
        self.assertEqual(quietly(check_imports.main, []), 2)


# ---------------------------------------------------------------------------
# wdict.py


def read_wdict(path):
    """What a file `wdict.write` wrote holds: the entries, synsets and
    reverse records by key, its info, and the first key it lists for each
    block, as the app reads them."""
    data = Path(path).read_bytes()
    assert data[:4] == b"WDIC"
    (version, entry_count, synset_count, per_block, info_at, info_length,
     reverse_count) = struct.unpack_from("<7I", data, 4)
    at = 32
    entry_table = [struct.unpack_from("<III", data, at + 12 * i) for i in range(entry_count)]
    at += 12 * entry_count
    synset_table = [struct.unpack_from("<II", data, at + 8 * i) for i in range(synset_count)]
    at += 8 * synset_count
    reverse_table = [struct.unpack_from("<III", data, at + 12 * i) for i in range(reverse_count)]

    def key_at(offset):
        return data[offset:data.index(b"\0", offset)].decode("utf-8")

    def records(offset, length):
        return zlib.decompress(data[offset:offset + length], -15).decode("utf-8").split("\x1e")

    def keyed(table):
        out, first_keys = {}, []
        for key_offset, offset, length in table:
            block = records(offset, length)
            first_keys.append((key_at(key_offset), block[0].split("\n")[0]))
            for record in block:
                key, *lines = record.split("\n")
                out[key] = lines
        return out, first_keys

    entries, entry_keys = keyed(entry_table)
    reverse, reverse_keys = keyed(reverse_table)
    synsets = [s.split("\n") for offset, length in synset_table for s in records(offset, length)]
    info = dict(l.split("=", 1) for l in data[info_at:info_at + info_length].decode("utf-8").split("\n"))
    return {"version": version, "per_block": per_block, "entries": entries, "synsets": synsets,
            "reverse": reverse, "info": info, "first_keys": entry_keys + reverse_keys}


class WdictTest(unittest.TestCase):
    def test_without_accents(self):
        self.assertEqual(wdict.without_accents("señor"), "senor")
        self.assertEqual(wdict.without_accents("comió"), "comio")
        self.assertEqual(wdict.without_accents("Ærøskøbing à côté"), "Ærøskøbing a cote")
        self.assertEqual(wdict.without_accents("naïve café"), "naive cafe")
        # Decomposed, it comes back composed.
        self.assertEqual(wdict.without_accents("café"), "cafe")
        # Hangul syllables have no accents: they aren't cut into their jamo.
        for word in ["한국어", "사랑", "꽃"]:
            self.assertEqual(wdict.without_accents(word), word)
        self.assertEqual(wdict.without_accents(""), "")

    def test_clean(self):
        self.assertEqual(wdict.clean("a\rb\nc\x1ed\0e"), "a b c de")
        self.assertEqual(wdict.clean("tab\tkept|too"), "tab\tkept|too")

    def entries(self, **words):
        entries = {}
        for key, (pos, redirects) in words.items():
            entry = entries[key] = wdict.new_entry()
            entry["pos"] = [(p, 1, [0]) for p in pos]
            entry["redirects"] = list(redirects)
        return entries

    def test_add_spellings_for_words_and_their_forms(self):
        entries = self.entries(**{"señor": ("n", ()), "comió": ((), ["comer"]), "comer": ("v", ())})
        wdict.add_spellings(entries)
        self.assertEqual(entries["senor"]["spellings"], ["señor"])
        self.assertEqual(entries["comio"]["spellings"], ["comió"])
        self.assertEqual(entries["comer"]["spellings"], [])
        # Only spellings: what they are comes from the word they spell.
        self.assertEqual(entries["senor"]["pos"], [])
        self.assertEqual(entries["comio"]["redirects"], [])

    def test_add_spellings_leaves_words_of_their_own_alone(self):
        # "papa" (potato) and "papá" (dad) are both words.
        entries = self.entries(papa=("n", ()), papá=("n", ()))
        # "como" is one, so "comó" isn't it typed without accents.
        entries.update(self.entries(como=("c", ()), comó=((), ["comer"])))
        # "esta" a form of its own: "está" isn't it typed without accents.
        entries.update(self.entries(esta=((), ["este"]), está=((), ["estar"])))
        wdict.add_spellings(entries)
        for key in ["papa", "como", "esta"]:
            self.assertEqual(entries[key]["spellings"], [], key)
        self.assertEqual(entries["esta"]["redirects"], ["este"])

    def test_add_spellings_for_forms_skips_words_with_translations(self):
        entries = self.entries(está=((), ["estar"]))
        entries["esta"] = wdict.new_entry()
        entries["esta"]["translations"] = {"en": ["this"]}
        wdict.add_spellings(entries)
        self.assertEqual(entries["esta"]["spellings"], [])
        # A word, though, is spelt by a word.
        entries = self.entries(señor=("n", ()))
        entries["senor"] = wdict.new_entry()
        entries["senor"]["translations"] = {"en": ["mister"]}
        wdict.add_spellings(entries)
        self.assertEqual(entries["senor"]["spellings"], ["señor"])

    def test_add_spellings_skips_entries_with_nothing_to_spell(self):
        entries = {"señor": wdict.new_entry()}
        wdict.add_spellings(entries)
        self.assertEqual(list(entries), ["señor"])

    def test_add_spellings_once(self):
        entries = self.entries(señor=("n", ()))
        wdict.add_spellings(entries)
        wdict.add_spellings(entries)
        self.assertEqual(entries["senor"]["spellings"], ["señor"])

    def test_write_round_trip(self):
        entries = {}
        # Enough for several blocks of entries, synsets and reverse records.
        for i in range(wdict.ENTRIES_PER_BLOCK * 2 + 5):
            entries[f"word{i:03}"] = wdict.new_entry()
        dog = entries["dog"] = wdict.new_entry()
        dog["display"] = "Dog"
        dog["pos"] = [("v", 1, [1]), ("n", 3, [0, 2])]
        dog["translations"] = {"it": ["cane", "", "a|b"], "de": ["Hund"]}
        entries["dogs"] = wdict.new_entry()
        entries["dogs"]["redirects"] = ["dog"]
        entries["dogs"]["spellings"] = ["dógs"]
        entries["bad\nkey"] = wdict.new_entry()
        synsets = [(["dog", "domestic dog"], "a canine\x1eanimal", ["it barked", "two", "three"]),
                   (["dog"], "to follow", [])]
        synsets += [([f"s{i}"], f"def {i}", []) for i in range(wdict.SYNSETS_PER_BLOCK + 3)]
        antonyms = [[["cat"], []], [[]]] + [[[]] for _ in synsets[2:]]
        reverse = {("it", "cane"): ["dog"], ("de", "hund"): ["dog", "hound"]}
        reverse.update({("fr", f"mot{i:03}"): [f"word{i:03}"] for i in range(wdict.ENTRIES_PER_BLOCK + 1)})
        info = {"language": "en", "name": "Test", "link": "https://example.com/{}"}
        with tempfile.TemporaryDirectory() as tmp:
            out = os.path.join(tmp, "test.wdict")
            quietly(wdict.write, out, entries, synsets, antonyms, info, reverse)
            self.assertFalse(os.path.exists(out + ".tmp"))
            read = read_wdict(out)

        self.assertEqual(read["version"], wdict.VERSION)
        self.assertEqual(read["per_block"], wdict.SYNSETS_PER_BLOCK)
        self.assertEqual(read["info"], info)
        self.assertEqual(len(read["entries"]), len(entries))
        # Most senses first; empty translations left out, bars made spaces.
        self.assertEqual(read["entries"]["dog"], ["WDog", "Pn0 2", "Pv1", "Tde Hund", "Tit cane|a b"])
        self.assertEqual(read["entries"]["dogs"], ["Rdog", "Sdógs"])
        self.assertEqual(read["entries"]["word000"], [])
        self.assertIn("bad key", read["entries"])
        self.assertEqual(len(read["synsets"]), len(synsets))
        # At most two examples, and nothing in a line that would end it.
        self.assertEqual(read["synsets"][0], ["dog|domestic dog", "cat|", "a canine animal",
                                              "it barked", "two"])
        self.assertEqual(read["synsets"][1], ["dog", "", "to follow"])
        self.assertEqual(read["reverse"]["de\thund"], ["dog", "hound"])
        self.assertEqual(len(read["reverse"]), len(reverse))
        # Each block's first key is where the app finds it, in order.
        for listed, first in read["first_keys"]:
            self.assertEqual(listed, first)
        keys = [k.encode("utf-8") for k, _ in read["first_keys"][:3]]
        self.assertEqual(keys, sorted(keys))
        self.assertGreater(len(read["first_keys"]), 4)


# ---------------------------------------------------------------------------
# build_dict.py


class InflectionTest(unittest.TestCase):
    def test_parse_gloss(self):
        self.assertEqual(build_dict.parse_gloss('a domestic animal; "the dog barked"; "dogs bark"'),
                         ("a domestic animal", ["the dog barked", "dogs bark"]))
        # A quote in the definition is part of it.
        self.assertEqual(build_dict.parse_gloss('the letter "a" written twice'),
                         ('the letter "a" written twice', []))
        self.assertEqual(build_dict.parse_gloss('the letter "a" doubled; "aa is rare"'),
                         ('the letter "a" doubled', ["aa is rare"]))
        self.assertEqual(build_dict.parse_gloss("  plain  \n"), ("plain", []))
        # Only examples: they stand in for the definition.
        self.assertEqual(build_dict.parse_gloss('"just this"'), ('"just this"', ["just this"]))

    def test_doubles(self):
        for word in ["hop", "big", "admit", "stop"]:
            self.assertTrue(build_dict.doubles(word), word)
        for word in ["hope", "box", "play", "snow", "meet", "go", "art"]:
            self.assertFalse(build_dict.doubles(word), word)

    def test_verb_forms(self):
        self.assertEqual(build_dict.verb_forms("hop"), ["hops", "hopped", "hopping"])
        self.assertEqual(build_dict.verb_forms("hope"), ["hopes", "hoped", "hoping"])
        self.assertEqual(build_dict.verb_forms("cry"), ["cries", "cried", "crying"])
        self.assertEqual(build_dict.verb_forms("die"), ["dies", "died", "dying"])
        self.assertEqual(build_dict.verb_forms("agree"), ["agrees", "agreed", "agreeing"])
        self.assertEqual(build_dict.verb_forms("watch"), ["watches", "watched", "watching"])
        # Stressed where spelling doesn't tell: both.
        self.assertEqual(build_dict.verb_forms("visit"),
                         ["visits", "visited", "visiting", "visitted", "visitting"])

    def test_adjective_forms(self):
        self.assertEqual(build_dict.adjective_forms("big"), ["bigger", "biggest"])
        self.assertEqual(build_dict.adjective_forms("late"), ["later", "latest"])
        self.assertEqual(build_dict.adjective_forms("happy"), ["happier", "happiest"])
        self.assertEqual(build_dict.adjective_forms("small"), ["smaller", "smallest"])

    def test_inflections_of_phrases(self):
        self.assertEqual(build_dict.inflections("ice cream", "n"), ["ice creams"])
        self.assertEqual(build_dict.inflections("fireman", "n"), ["firemans", "firemen"])
        self.assertEqual(build_dict.inflections("look up", "v"),
                         ["looks up", "looked up", "looking up"])
        self.assertEqual(build_dict.inflections("very big", "a"), [])
        self.assertEqual(build_dict.inflections("quickly", "r"), [])
        self.assertEqual(build_dict.inflections("x", "n"), [])


WORDNET = {
    "data.noun": "",
    "index.noun": "",
    "noun.exc": "",
    "data.verb": "  1 This is a licence line.\n"
                 "00000010 29 v 01 hop 0 000 | jump lightly; \"he hopped about\"\n",
    "index.verb": "  1 This is a licence line.\nhop v 1 0 1 0 00000010\n",
    "verb.exc": "\n",
    # good <-> bad, word to word; bad -> big, synset to synset ("0000").
    "data.adj": "00000001 00 a 01 good 0 001 ! 00000002 a 0101 | having desirable qualities\n"
                "00000002 00 a 01 bad 0 002 ! 00000001 a 0101 ! 00000003 a 0000 | not good\n"
                "00000003 00 a 01 big 0 000 | large\n",
    "index.adj": "good a 1 1 ! 1 0 00000001\n"
                 "bad a 1 1 ! 1 0 00000002\n"
                 "big a 1 0 1 0 00000003\n",
    "adj.exc": "\nbetter good\n   \nworse bad\nfoo nothing\n",
    "data.adv": "",
    "index.adv": "",
    "adv.exc": "",
}


class BuildDictTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with tempfile.TemporaryDirectory() as tmp:
            for name, text in WORDNET.items():
                Path(tmp, name).write_text(text, encoding="utf-8")
            with mock.patch.object(build_dict, "write") as write:
                build_dict.main(tmp, os.path.join(tmp, "out.wdict"))
        (_, cls.entries, cls.synsets, cls.antonyms, info), _ = write.call_args
        assert info is build_dict.INFO

    def synset(self, lemma):
        return next(i for i, s in enumerate(self.synsets) if s[0] == [lemma])

    def test_antonyms_between_words_only(self):
        self.assertEqual(self.antonyms[self.synset("good")], [["bad"]])
        # Not "big", the synset pointer's target synset's first word.
        self.assertEqual(self.antonyms[self.synset("bad")], [["good"]])
        self.assertEqual(self.antonyms[self.synset("big")], [[]])

    def test_glosses(self):
        self.assertEqual(self.synsets[self.synset("hop")], (["hop"], "jump lightly", ["he hopped about"]))

    def test_exceptions_skip_blank_lines(self):
        self.assertEqual(self.entries["better"]["redirects"], ["good"])
        self.assertEqual(self.entries["worse"]["redirects"], ["bad"])
        # Nothing to point at.
        self.assertNotIn("foo", self.entries)

    def test_regular_inflections_point_at_their_base(self):
        forms = {"hops": "hop", "hopped": "hop", "hopping": "hop",
                 "bigger": "big", "biggest": "big", "gooder": "good"}
        for form, base in forms.items():
            self.assertEqual(self.entries[form]["redirects"], [base], form)
        # Not "hoped" or "hoping", which are "hope"'s.
        self.assertNotIn("hoping", self.entries)
        self.assertNotIn("biger", self.entries)
        self.assertEqual(self.entries["hop"]["pos"], [("v", 1, [self.synset("hop")])])
        self.assertEqual(self.entries["hop"]["display"], "hop")


# ---------------------------------------------------------------------------
# build_wiktionary.py


def wiktionary(records, language, ranks=None):
    """What build_wiktionary.main hands `write` for an extract of `records`:
    (entries, synsets, antonyms, info, reverse)."""
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "extract.jsonl")
        with open(path, "w", encoding="utf-8") as f:
            for record in records:
                f.write(json.dumps({"lang_code": language, **record}) + "\n")
        with mock.patch.object(build_wiktionary, "write") as write, \
                mock.patch.object(build_wiktionary, "load_ranks", return_value=ranks or {}):
            build_wiktionary.main(path, language, os.path.join(tmp, "out.wdict"))
    (_, entries, synsets, antonyms, info, reverse), _ = write.call_args
    return entries, synsets, antonyms, info, reverse


def sense(gloss, synonyms=(), antonyms=()):
    return {"glosses": [gloss], "synonyms": [{"word": w} for w in synonyms],
            "antonyms": [{"word": w} for w in antonyms]}


class BuildWiktionaryTest(unittest.TestCase):
    def test_fold(self):
        self.assertEqual(build_wiktionary.fold("Straße", "de"), "strasse")
        self.assertEqual(build_wiktionary.fold("l’acqua", "it"), "l'acqua")
        self.assertEqual(build_wiktionary.fold("Iİ", "tr"), "ıi")
        self.assertEqual(build_wiktionary.fold("Iİ", "en"), "ii̇")

    def test_reverse_puts_the_commonest_first_casefolded(self):
        records = [
            {"word": "Gasse", "pos": "noun", "senses": [sense("lane"), sense("alley"), sense("street")],
             "translations": [{"lang_code": "en", "word": "street"}]},
            {"word": "Straße", "pos": "noun", "senses": [sense("road")],
             "translations": [{"lang_code": "en", "word": "street"}]},
        ]
        # Ranked the way the frequency lists write it: "ß" folds to "ss".
        _, _, _, _, reverse = wiktionary(records, "de", {"strasse": 0, "gasse": 1})
        self.assertEqual(reverse[("en", "street")], ["Straße", "Gasse"])
        # Unranked, the one with more senses comes first.
        _, _, _, _, reverse = wiktionary(records, "de")
        self.assertEqual(reverse[("en", "street")], ["Gasse", "Straße"])

    def test_sense_synonyms_and_antonyms(self):
        records = [{"word": "fast", "pos": "adj", "senses": [
            sense("quick", ["rapid", "speedy", "fast", "what?"], ["slow"]),
            sense("firmly fixed", ["fixed"], ["loose"]),
        ]}]
        entries, synsets, antonyms, _, _ = wiktionary(records, "en")
        self.assertEqual(synsets[0], (["fast", "rapid", "speedy"], "quick", []))
        self.assertEqual(antonyms[0], [["slow"], [], []])
        self.assertEqual(synsets[1], (["fast", "fixed"], "firmly fixed", []))
        self.assertEqual(antonyms[1], [["loose"], []])
        self.assertEqual(entries["fast"]["pos"], [("a", 2, [0, 1])])

    def test_related_words_merge_across_entries(self):
        records = [
            {"word": "fast", "pos": "adj", "senses": [sense("quick", ["rapid"], ["slow"])],
             "synonyms": [{"word": "rapid"}, {"word": "Quick"}], "antonyms": [{"word": "slow"}, {"word": "sluggish"}]},
            # Another etymology: its senses join the first's.
            {"word": "fast", "pos": "adj", "senses": [sense("firmly fixed")],
             "synonyms": [{"word": "secure"}], "antonyms": [{"word": "loose"}]},
            {"word": "fast", "pos": "verb", "senses": [sense("to not eat")]},
        ]
        entries, synsets, antonyms, _, _ = wiktionary(records, "en")
        self.assertEqual(synsets[0][0], ["fast", "rapid", "Quick"])
        self.assertEqual(antonyms[0], [["slow", "sluggish"], [], []])
        self.assertEqual(synsets[1][0], ["fast", "secure"])
        self.assertEqual(antonyms[1], [["loose"], []])
        self.assertEqual(entries["fast"]["pos"], [("a", 2, [0, 1]), ("v", 1, [2])])
        for s, a in zip(synsets, antonyms):
            self.assertEqual(len(s[0]), len(a))

    def test_parts_of_speech(self):
        cases = {"num": "u", "det": "t", "article": "t", "contraction": "k", "participle": "v",
                 "prep_phrase": "e", "adv_phrase": "r", "name": "n", "abbrev": "b", "idiom": "p",
                 "proverb": "p", "pron": "o", "conj": "c", "intj": "i"}
        records = [{"word": f"w{pos}", "pos": pos, "senses": [sense("x")]} for pos in cases]
        records.append({"word": "wprefix", "pos": "prefix", "senses": [sense("x")]})
        entries, _, _, _, _ = wiktionary(records, "en")
        for pos, code in cases.items():
            self.assertEqual([p for p, _, _ in entries[f"w{pos}"]["pos"]], [code], pos)
        self.assertNotIn("wprefix", entries)

    def test_senses_are_capped_without_orphans(self):
        many = build_wiktionary.MAX_SENSES + 2
        records = [
            {"word": "set", "pos": "verb", "senses": [sense(f"meaning {i}") for i in range(many)]},
            # No room left: its synonyms go with the first sense there is.
            {"word": "set", "pos": "verb", "senses": [sense("another"), sense("and another")],
             "synonyms": [{"word": "put"}]},
            {"word": "set", "pos": "noun", "senses": [sense("a collection")]},
        ]
        entries, synsets, antonyms, _, _ = wiktionary(records, "en")
        verb, noun = entries["set"]["pos"]
        self.assertEqual(verb, ("v", many + 2, list(range(build_wiktionary.MAX_SENSES))))
        self.assertEqual(noun, ("n", 1, [build_wiktionary.MAX_SENSES]))
        self.assertEqual(len(synsets), build_wiktionary.MAX_SENSES + 1)
        self.assertEqual(len(antonyms), len(synsets))
        used = sorted(i for e in entries.values() for _, _, ids in e["pos"] for i in ids)
        self.assertEqual(used, list(range(len(synsets))))
        self.assertEqual(synsets[0][0], ["set", "put"])

    def test_forms_redirect_to_kept_words(self):
        records = [
            {"word": "dogs", "pos": "noun", "senses": [{"glosses": ["plural of dog"], "tags": ["form-of"],
                                                         "form_of": [{"word": "dog"}]}]},
            {"word": "dog", "pos": "noun", "senses": [sense("an animal")],
             "forms": [{"form": "doggo"}, {"form": "have", "tags": ["auxiliary"]}]},
            {"word": "cats", "pos": "noun", "senses": [{"glosses": ["plural of cat"], "tags": ["form-of"],
                                                         "form_of": [{"word": "cat"}]}]},
        ]
        entries, _, _, _, _ = wiktionary(records, "en")
        self.assertEqual(entries["dogs"]["redirects"], ["dog"])
        self.assertEqual(entries["doggo"]["redirects"], ["dog"])
        self.assertNotIn("have", entries)
        # "cat" isn't in it: nothing to point at.
        self.assertNotIn("cats", entries)


if __name__ == "__main__":
    unittest.main()
