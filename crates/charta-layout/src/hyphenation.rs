//! Pure-Rust, zero-dependency Knuth-Liang automatic hyphenation engine.
//!
//! Implements Liang's pattern-matching algorithm (`.word.` boundary markers,
//! odd digits enabling break points, even digits suppressing them, language-specific
//! `left_min` / `right_min` minima, and minimum word length >= 5) using a compact,
//! deterministic flat arena trie initialized once via [`std::sync::OnceLock`].
//!
//! Supports explicit soft hyphens (`\u{00AD}` / `&shy;`), hard hyphens (`-` / `\u{2010}`),
//! punctuation-wrapped words, case-insensitive matching with exact UTF-8 byte offsets
//! mapped back into the caller's original `&str`, and embedded patterns for English
//! (`en` / `en-US` / `en-GB`), German (`de`), and French (`fr`).

use std::sync::OnceLock;

/// Unicode soft hyphen (`&shy;`).
pub const SOFT_HYPHEN: char = '\u{00AD}';

/// Minimum word length (in Unicode scalar values) eligible for automatic hyphenation.
const MIN_AUTO_WORD_LEN: usize = 5;

/// CSS `hyphens` property mode.
///
/// Defined locally in `charta-layout` so the hyphenation engine remains decoupled
/// from `charta-css` cascade types and can be wired directly from `inline.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HyphensMode {
    /// Never break words at soft, hard, or automatic hyphenation points.
    None,
    /// Break only at explicit soft hyphens (`\u{00AD}`) and after hard hyphens (`-`, `\u{2010}`).
    #[default]
    Manual,
    /// Honor explicit soft hyphens (`\u{00AD}`) when present in a word; otherwise apply
    /// language-aware Knuth-Liang automatic hyphenation (while also allowing breaks after
    /// hard hyphens).
    Auto,
}

/// Supported built-in hyphenation languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Language {
    English,
    German,
    French,
    Spanish,
    Italian,
    Dutch,
    Portuguese,
}

impl Language {
    fn from_tag(lang: Option<&str>) -> Self {
        let Some(raw) = lang else {
            return Self::English;
        };
        let primary = raw.split(['-', '_']).next().unwrap_or("").trim();
        if primary.eq_ignore_ascii_case("de") {
            Self::German
        } else if primary.eq_ignore_ascii_case("fr") {
            Self::French
        } else if primary.eq_ignore_ascii_case("es") {
            Self::Spanish
        } else if primary.eq_ignore_ascii_case("it") {
            Self::Italian
        } else if primary.eq_ignore_ascii_case("nl") {
            Self::Dutch
        } else if primary.eq_ignore_ascii_case("pt") {
            Self::Portuguese
        } else {
            Self::English
        }
    }

    const fn minima(self) -> (usize, usize) {
        match self {
            Self::English => (2, 3),
            Self::German
            | Self::French
            | Self::Spanish
            | Self::Italian
            | Self::Dutch
            | Self::Portuguese => (2, 2),
        }
    }

    fn trie(self) -> &'static PatternTrie {
        static EN_TRIE: OnceLock<PatternTrie> = OnceLock::new();
        static DE_TRIE: OnceLock<PatternTrie> = OnceLock::new();
        static FR_TRIE: OnceLock<PatternTrie> = OnceLock::new();
        static ES_TRIE: OnceLock<PatternTrie> = OnceLock::new();
        static IT_TRIE: OnceLock<PatternTrie> = OnceLock::new();
        static NL_TRIE: OnceLock<PatternTrie> = OnceLock::new();
        static PT_TRIE: OnceLock<PatternTrie> = OnceLock::new();
        match self {
            Self::English => EN_TRIE.get_or_init(|| PatternTrie::build(ENGLISH_PATTERNS)),
            Self::German => DE_TRIE.get_or_init(|| PatternTrie::build(GERMAN_PATTERNS)),
            Self::French => FR_TRIE.get_or_init(|| PatternTrie::build(FRENCH_PATTERNS)),
            Self::Spanish => ES_TRIE.get_or_init(|| PatternTrie::build(SPANISH_PATTERNS)),
            Self::Italian => IT_TRIE.get_or_init(|| PatternTrie::build(ITALIAN_PATTERNS)),
            Self::Dutch => NL_TRIE.get_or_init(|| PatternTrie::build(DUTCH_PATTERNS)),
            Self::Portuguese => PT_TRIE.get_or_init(|| PatternTrie::build(PORTUGUESE_PATTERNS)),
        }
    }
}

/// Flat arena trie node storing sparse non-zero Liang priority values.
struct TrieNode {
    /// Start index into `PatternTrie::edges`.
    edges_start: u32,
    /// Number of outgoing edges stored contiguously in `PatternTrie::edges`.
    edges_len: u16,
    /// Start index into `PatternTrie::levels`.
    levels_start: u32,
    /// Number of sparse `(position, level)` entries for a pattern ending at this node.
    levels_len: u8,
}

/// Deterministic, zero-unsafe flat arena trie for Knuth-Liang patterns.
struct PatternTrie {
    nodes: Vec<TrieNode>,
    edges: Vec<(char, u32)>,
    levels: Vec<(u8, u8)>,
}

impl PatternTrie {
    /// Builds a flat arena trie from whitespace-separated Liang pattern strings.
    fn build(raw_patterns: &str) -> Self {
        struct BuildNode {
            children: Vec<(char, usize)>,
            levels: Vec<(u8, u8)>,
        }

        let mut arena = vec![BuildNode {
            children: Vec::new(),
            levels: Vec::new(),
        }];

        for pat in raw_patterns.split_whitespace() {
            let mut cur = 0usize;
            let mut pos: u8 = 0;
            let mut sparse_levels: Vec<(u8, u8)> = Vec::new();
            let mut pending_digit: u8 = 0;

            for ch in pat.chars() {
                if let Some(digit) = ch.to_digit(10) {
                    pending_digit = digit as u8;
                } else {
                    if pending_digit > 0 {
                        sparse_levels.push((pos, pending_digit));
                        pending_digit = 0;
                    }
                    let next = if let Some((_, idx)) =
                        arena[cur].children.iter().find(|(c, _)| *c == ch)
                    {
                        *idx
                    } else {
                        let idx = arena.len();
                        arena.push(BuildNode {
                            children: Vec::new(),
                            levels: Vec::new(),
                        });
                        arena[cur].children.push((ch, idx));
                        idx
                    };
                    cur = next;
                    pos = pos.saturating_add(1);
                }
            }
            if pending_digit > 0 {
                sparse_levels.push((pos, pending_digit));
            }
            if !sparse_levels.is_empty() {
                // Keep the highest level if duplicate patterns appear.
                for (p, lvl) in sparse_levels {
                    if let Some((_, existing)) =
                        arena[cur].levels.iter_mut().find(|(ep, _)| *ep == p)
                    {
                        *existing = (*existing).max(lvl);
                    } else {
                        arena[cur].levels.push((p, lvl));
                    }
                }
            }
        }

        // Flatten into contiguous arrays in BFS/DFS order so each node's children
        // occupy a single sorted slice (enabling fast binary search when fanout grows).
        let mut nodes = Vec::with_capacity(arena.len());
        let mut edges = Vec::new();
        let mut levels = Vec::new();

        for mut bn in arena {
            bn.children.sort_unstable_by_key(|(c, _)| *c);
            let edges_start = edges.len() as u32;
            let edges_len = bn.children.len() as u16;
            for (c, idx) in bn.children {
                edges.push((c, idx as u32));
            }
            let levels_start = levels.len() as u32;
            let levels_len = bn.levels.len() as u8;
            levels.extend(bn.levels);
            nodes.push(TrieNode {
                edges_start,
                edges_len,
                levels_start,
                levels_len,
            });
        }

        Self {
            nodes,
            edges,
            levels,
        }
    }

    #[inline]
    fn find_child(&self, node_idx: usize, ch: char) -> Option<usize> {
        let node = &self.nodes[node_idx];
        let start = node.edges_start as usize;
        let slice = &self.edges[start..start + node.edges_len as usize];
        if slice.len() <= 8 {
            slice
                .iter()
                .find(|(c, _)| *c == ch)
                .map(|(_, idx)| *idx as usize)
        } else {
            slice
                .binary_search_by_key(&ch, |(c, _)| *c)
                .ok()
                .map(|pos| slice[pos].1 as usize)
        }
    }

    /// Evaluates Knuth-Liang priority levels for a lowercase alphabetic word.
    ///
    /// Returns a vector of length `chars.len() + 3` where `levels[k + 1]` is the
    /// hyphenation level for splitting before character index `k`.
    fn evaluate(&self, chars: &[char]) -> Vec<u8> {
        let mut padded = Vec::with_capacity(chars.len() + 2);
        padded.push('.');
        padded.extend_from_slice(chars);
        padded.push('.');

        let mut out = vec![0u8; padded.len() + 1];

        for start in 0..padded.len() {
            let mut node_idx = 0usize;
            for &ch in &padded[start..] {
                let Some(next) = self.find_child(node_idx, ch) else {
                    break;
                };
                node_idx = next;
                let node = &self.nodes[node_idx];
                if node.levels_len > 0 {
                    let lstart = node.levels_start as usize;
                    let lslice = &self.levels[lstart..lstart + node.levels_len as usize];
                    for &(pos, lvl) in lslice {
                        let target = start + pos as usize;
                        if target < out.len() && lvl > out[target] {
                            out[target] = lvl;
                        }
                    }
                }
            }
        }

        out
    }
}

/// Returns `true` if `ch` is an explicit hard hyphen character after which a break is allowed.
#[inline]
const fn is_hard_hyphen(ch: char) -> bool {
    matches!(ch, '-' | '\u{2010}')
}

/// Returns `true` if `text` looks like a URL, email address, file path, or code identifier
/// that should not be automatically hyphenated.
fn is_unbreakable_token(text: &str) -> bool {
    text.contains("://")
        || text.contains('@')
        || text.contains('/')
        || text.contains('\\')
        || text.contains('_')
}

/// Returns `true` if `ch` is considered part of a hyphenatable alphabetic word core.
#[inline]
fn is_word_letter(ch: char) -> bool {
    ch.is_alphabetic()
}

/// Lowercases a single Unicode scalar value to a single scalar value so character
/// indices remain 1:1 with the original slice's byte offset table.
#[inline]
fn fold_char(ch: char) -> char {
    if ch.is_ascii() {
        ch.to_ascii_lowercase()
    } else {
        ch.to_lowercase().next().unwrap_or(ch)
    }
}

/// Computes automatic Knuth-Liang hyphenation byte offsets for a single pure-alphabetic core.
fn auto_hyphenate_core(core: &str, base_offset: usize, lang: Language, out: &mut Vec<usize>) {
    let mut lower_chars = Vec::new();
    let mut byte_offsets = Vec::new();
    for (byte_idx, ch) in core.char_indices() {
        lower_chars.push(fold_char(ch));
        byte_offsets.push(base_offset + byte_idx);
    }
    let char_len = lower_chars.len();
    if char_len < MIN_AUTO_WORD_LEN {
        return;
    }

    let (left_min, right_min) = lang.minima();
    if char_len < left_min + right_min {
        return;
    }

    let levels = lang.trie().evaluate(&lower_chars);
    let max_k = char_len - right_min;
    for k in left_min..=max_k {
        if levels[k + 1] % 2 == 1 {
            let offset = byte_offsets[k];
            if offset > 0 {
                out.push(offset);
            }
        }
    }
}

/// Returns sorted, valid UTF-8 byte offsets within `word` where a hyphenation break is allowed.
///
/// Every returned offset `i` satisfies `1 <= i < word.len()` and `word.is_char_boundary(i)`.
///
/// - [`HyphensMode::None`]: always returns an empty vector.
/// - [`HyphensMode::Manual`]: returns break offsets at soft hyphens (`\u{00AD}`) and
///   immediately after hard hyphens (`-`, `\u{2010}`).
/// - [`HyphensMode::Auto`]: honors explicit soft hyphens (`\u{00AD}`) if present in a
///   hyphen-delimited segment; otherwise applies language-aware Knuth-Liang patterns to
///   each alphabetic core (ignoring surrounding punctuation and skipping URLs/identifiers).
#[must_use]
pub fn hyphenation_points(word: &str, lang: Option<&str>, mode: HyphensMode) -> Vec<usize> {
    if mode == HyphensMode::None || word.len() < 2 {
        return Vec::new();
    }

    let language = Language::from_tag(lang);
    let mut points = Vec::new();
    let word_len = word.len();

    let mut seg_start = 0usize;
    for (idx, ch) in word.char_indices() {
        if is_hard_hyphen(ch) {
            process_segment(
                &word[seg_start..idx],
                seg_start,
                word_len,
                language,
                mode,
                &mut points,
            );
            let after = idx + ch.len_utf8();
            if idx > 0
                && after < word_len
                && word[seg_start..idx].chars().any(is_word_letter)
                && word[after..].chars().any(is_word_letter)
            {
                points.push(after);
            }
            seg_start = after;
        }
    }

    if seg_start < word_len {
        process_segment(
            &word[seg_start..word_len],
            seg_start,
            word_len,
            language,
            mode,
            &mut points,
        );
    }

    points.retain(|&offset| offset > 0 && offset < word_len && word.is_char_boundary(offset));
    points
}

fn process_segment(
    segment: &str,
    base_offset: usize,
    total_word_len: usize,
    language: Language,
    mode: HyphensMode,
    out: &mut Vec<usize>,
) {
    if segment.is_empty() {
        return;
    }

    // Check for explicit soft hyphens first. In `Manual` mode we only ever break at
    // soft/hard hyphens; in `Auto` mode explicit soft hyphens override automatic patterns
    // for the segment containing them.
    let mut has_soft_hyphen = false;
    for (rel_idx, ch) in segment.char_indices() {
        if ch == SOFT_HYPHEN {
            has_soft_hyphen = true;
            let abs_idx = base_offset + rel_idx;
            let after = abs_idx + SOFT_HYPHEN.len_utf8();
            if abs_idx > 0 && after < total_word_len {
                out.push(abs_idx);
            }
        }
    }

    if has_soft_hyphen || mode == HyphensMode::Manual {
        return;
    }

    // Strip leading and trailing non-alphabetic punctuation (e.g. `(word),`).
    let leading_end = segment
        .char_indices()
        .find(|(_, ch)| is_word_letter(*ch))
        .map(|(idx, _)| idx);
    let Some(core_start) = leading_end else {
        return;
    };
    let core_end = segment
        .char_indices()
        .rev()
        .find(|(_, ch)| is_word_letter(*ch))
        .map_or(segment.len(), |(idx, ch)| idx + ch.len_utf8());

    let core = &segment[core_start..core_end];
    if is_unbreakable_token(core) {
        return;
    }

    // Only auto-hyphenate pure alphabetic cores (skipping tokens with internal digits,
    // apostrophes like "don't", slashes, etc.).
    if !core.chars().all(is_word_letter) {
        return;
    }

    auto_hyphenate_core(core, base_offset + core_start, language, out);
}

/// Removes all Unicode soft hyphen (`\u{00AD}`) characters from `text`.
#[must_use]
pub fn strip_soft_hyphens(text: &str) -> String {
    if text.contains(SOFT_HYPHEN) {
        text.replace(SOFT_HYPHEN, "")
    } else {
        text.to_owned()
    }
}

/// Finds the widest valid hyphenated prefix of `word` that fits within `max_width`.
///
/// For each candidate break offset (widest first), this helper measures `prefix` with
/// `measure_fn`, appending `'-'` when `prefix` does not already end with a hard hyphen
/// (`'-'` or `'\u{2010}'`). Any soft hyphens inside `prefix` are stripped for measurement.
///
/// Returns `Some((prefix, remainder))` referencing slices of `word`:
/// - When breaking at a soft hyphen `\u{00AD}`, `remainder` begins immediately after the
///   soft hyphen (consuming it cleanly).
/// - When breaking after a hard hyphen, `prefix` already ends with that hyphen.
/// - When breaking at an automatic Knuth-Liang point, callers should append `'-'` when
///   rendering `prefix` (it was already included in the width passed to `measure_fn`).
#[must_use]
pub fn split_at_best_hyphen<'a>(
    word: &'a str,
    max_width: f32,
    lang: Option<&str>,
    mode: HyphensMode,
    mut measure_fn: impl FnMut(&str) -> f32,
) -> Option<(&'a str, &'a str)> {
    let points = hyphenation_points(word, lang, mode);
    if points.is_empty() {
        return None;
    }

    let mut scratch = String::new();
    for offset in points.into_iter().rev() {
        let prefix = &word[..offset];
        let rest_raw = &word[offset..];
        let remainder = rest_raw.strip_prefix(SOFT_HYPHEN).unwrap_or(rest_raw);
        let already_hyphenated = prefix.ends_with(is_hard_hyphen);

        let width = if !already_hyphenated || prefix.contains(SOFT_HYPHEN) {
            scratch.clear();
            for ch in prefix.chars() {
                if ch != SOFT_HYPHEN {
                    scratch.push(ch);
                }
            }
            if !already_hyphenated {
                scratch.push('-');
            }
            measure_fn(&scratch)
        } else {
            measure_fn(prefix)
        };

        if width <= max_width {
            return Some((prefix, remainder));
        }
    }

    None
}

// ============================================================================
// Embedded Knuth-Liang Pattern Tables (English, German, French)
// ============================================================================

/// Compact English (`en` / `en-US` / `en-GB`) Knuth-Liang patterns.
///
/// Covers Latin/Greek prefixes, productive English suffixes, double consonants,
/// morphological splits, consonant-cluster protections, and general syllable rules.
const ENGLISH_PATTERNS: &str = "\
.ac3c .ac3t .ad3d .ad3m .ad3v .af3f .ag3g .al3g .al3l .al3t .an3t .ap3p \
.ar3b .ar3c .ar3g .ar3m .ar3t .as3c .as3p .as3s .at3t .au3t .au3to \
.bi3o .bi4s \
.cir3c .com3 .con3 .cor3 .coun3ter \
.de3c .de3f .de3g .de3l .de3m .de3n .de3p .de3r .de3s .de3t .de3v .de4a .dis3 \
.doc4u .do4c .ec3o .ef3f .el3e .em3b .em3p .en3c .en3d .en3g .en3s .en3t .en3v \
.ep3i .eq3u .es3t .ex3a .ex3c .ex3e .ex3i .ex3o .ex3p .ex3t .ex5tra \
.ex5tra3o .extra5or \
.for3m .for3t .frag3m \
.ge3o .gov3 .gr4a \
.he3m .hi3e .ho3m .hy3d .hy3p .hy3per \
.il3l .im3b .im3m .im3p .in3c .in3d .in3e .in3f .in3g .in3i .in3j .in3l .in3n \
.in3o .in3p .in3q .in3s .in3t .in3v .in3ter .in5ter3n \
.ir3r .is3o \
.mac3r .mic3r .mis3 .mul3t .mul3ti \
.ne3o .non3 \
.ob3j .ob3l .ob3s .ob3t .oc3c .oc3t .of3f .om3n .op3p .op3t .or3g .or3t .out3 \
.over3 \
.pa4g .pag3i .par3a .per3 .ph4o .pre3 .pro3 .pseu3d \
.re3c .re3d .re3f .re3g .re3j .re3l .re3m .re3n .re3p .re3q .re3s .re3t \
.re3v .re4ad .re5spon .ret3r \
.sem3i .st4r .sub3 .sup3 .su5per .sym3 .syn3 \
.th4e .th4o .tr4a .trans5 .tri3 .ty4p \
.ul3tra .un3a .un3c .un3d .un3e .un3f .un3i .un3l .un3p .un3r .un3s .un3t \
.un3der .up3 .ver3 \
\
b1b c1c d1d f1f g1g k1k l1l m1m n1n p1p r1r s1s t1t z1z \
b1c b1d b1f b1g b1j b1k b1m b1n b1p b1s b1t b1v \
c1b c1d c1f c1g c1j c1m c1n c1p c1s c1t c1v \
d1b d1c d1f d1j d1k d1l d1m d1n d1p d1s d1t d1v d1w \
f1b f1c f1d f1g f1j f1k f1m f1n f1p f1s f1t f1v \
g1b g1c g1d g1f g1j g1k g1m g1n g1p g1s g1t g1v \
k1b k1c k1d k1f k1g k1j k1l k1m k1n k1p k1r k1s k1t k1v \
l1b l1c l1d l1f l1g l1j l1k l1m l1n l1p l1q l1r l1s l1t l1v l1w \
m1b m1c m1d m1f m1g m1j m1k m1l m1n m1p m1q m1r m1s m1t m1v \
n1b n1c n1d n1f n1j n1k n1l n1m n1p n1q n1r n1s n1t n1v n1w \
p1b p1c p1d p1f p1g p1j p1k p1m p1n p1s p1t p1v \
r1b r1c r1d r1f r1g r1j r1k r1l r1m r1n r1p r1q r1s r1t r1v r1w \
s1b s1d s1f s1g s1j s1q s1v \
t1b t1c t1d t1f t1g t1j t1k t1l t1m t1n t1p t1s t1v t1w \
v1b v1c v1d v1f v1g v1l v1m v1n v1p v1r v1s v1t \
x1b x1c x1d x1f x1g x1l x1m x1n x1p x1r x1s x1t \
\
c4h c4k d4g g4h g4n k4n n4g p4h q4u s4h t4h w4h w4r \
b4l b4r c4l c4r d4r f4l f4r g4l g4r p4l p4r t4r \
s4c s4k s4l s4m s4n s4p s4t s4w \
a2i a2u a2y e2a e2e e2i e2u e2y i2e o2a o2i o2o o2u o2y u2e u2i \
t4i4o s4i4o c4i4o t4i4a s4i4a c4i4a t4i4e s4i4e c4i4e \
4e. 4ed. 4er. 4ers. 4es. 4s. 4y. 4ly. 4ry. \
2n4t. 2n4d. 2r4t. 2r4d. 2s4t. 2l4t. 2l4d. 2p4t. 2k4t. 2m4p. 2n4k. \
4p4h4y 4t4h4m \
\
a5tion e5tion i5tion o5tion u5tion n5tion r5tion l5tion c5tion p5tion s5tion \
a5sion e5sion i5sion o5sion u5sion n5sion r5sion l5sion \
5tial 5cial 5xion 5cion \
5ment 5ness 5less 5ship 5hood 5ward 5wise 5fold \
3ful 3ture 3sure \
3graph 3gram 3scope 3meter 3metry 3logy 3nomy 3cracy 3path 3phil \
3phy 3phic 3form 3port 3press 3struct 3tract 3ject 3spect 3duct 3vert \
3line 3mark 3work 3side 3time 3self 3load 3node 3page 3mode 3code \
\
.al4g al5go go5ri \
ac5ces ces5si si5bil bil5i \
a5mor mor5ti ti5za \
ar5chi chi5tec tec5ture \
bib5li li5o o5gra gra5phy \
cal5cu cu5la \
com5pat pat5i i5bil \
com5pli \
con5fig fig5u u5ra \
con5for for5m \
de5ter ter5mi mi5nis \
de5vel el5op \
dis5tri tri5bu bu5tion \
doc5u u5men men5ta \
en5gi gi5neer \
en5vi vi5ron \
ex5tra5or or5di di5nary \
fi5nan \
frag5men \
gov5er er5nance \
hy5phen phen5a \
im5ple ple5men \
in5fra fra5struc \
in5ter ter5na na5tion tion5al al5i i5za \
man5age \
mea5sure \
op5ti ti5mi mi5za \
or5ga ga5ni ni5za \
pag5i i5na \
par5a a5graph \
per5for \
pub5li li5ca \
quar5ter \
re5con con5cil cil5i i5a \
re4pres rep5re pre5sen \
re5quire \
re5spon spon5si i5ties \
spec5i i5fi fi5ca \
style5sheet \
tran4s5for for5ma \
ty5pog po6g pog5ra ra5phy \
vi5su su5al al5i \
";

/// Compact German (`de` / `de-DE` / `de-AT` / `de-CH`) Knuth-Liang patterns.
const GERMAN_PATTERNS: &str = "\
.ab3 .an3 .auf3 .aus3 .be3 .bei3 .dar3 .ein3 .ent3 .er3 .fort3 .ge3 .her3 \
.hin3 .kon3 .mit3 .nach3 .ober3 .pro3 .sub3 .über3 .um3 .un3 .unter3 .ver3 \
.vor3 .wid3er .zer3 .zu3 .zurück3 \
c4h c4k p4h p4f q4u s4c4h t4h s4p s4t \
t4r p4r k4r g4r b4r d4r f4r \
e4i i4e a4u e4u ä4u \
b1b c1c d1d f1f g1g k1k l1l m1m n1n p1p r1r s1s t1t z1z \
b1l b1n b1r b1s b1t \
d1g d1l d1m d1n d1r d1s d1t \
f1l f1n f1r f1s f1t \
g1b g1d g1l g1m g1n g1r g1s g1t \
k1l k1m k1n k1r k1s k1t \
l1b l1c l1d l1f l1g l1k l1m l1n l1p l1r l1s l1t l1v l1w l1z \
m1b m1d m1f m1g m1k m1l m1n m1p m1r m1s m1t m1z \
n1b n1c n1d n1f n1g n1k n1l n1m n1p n1r n1s n1t n1v n1w n1z \
p1l p1n p1r p1s p1t \
r1b r1c r1d r1f r1g r1k r1l r1m r1n r1p r1s r1t r1v r1w r1z \
s1b s1d s1f s1g s1k s1l s1m s1n s1p s1r s1t s1w s1z \
t1b t1d t1f t1g t1k t1l t1m t1n t1p t1r t1s t1w t1z \
z1b z1d z1g z1k z1l z1m z1n z1p z1r z1s z1t \
3ung 3heit 3keit 3schaft 3lich 3bar 3sam 3nis 3tum 3chen 3lein \
5tion 5sion 3tät 5ment \
t4i4o s4i4o ch5n n4ung r4ung t4ung \
do3ku ku3men men3ta ty3po po3gra gra3fie rech5n \
in3ter ter3na na3tio tion3al al3i i3sie sie3rung \
frag3men men3tie tie3rung \
ver3ant an4t ant3wor t4w wor3tung \
";

/// Compact French (`fr` / `fr-FR` / `fr-CA` / `fr-BE` / `fr-CH`) Knuth-Liang patterns.
const FRENCH_PATTERNS: &str = "\
.an3 .ap3 .com3 .con3 .de3 .dé3 .des3 .dés3 .dis3 .en3 .em3 .ex3 .im3 .in3 \
.inter3 .ir3 .mal3 .mé3 .non3 .par3 .per3 .pré3 .pro3 .re3 .ré3 .sous3 \
.sub3 .sur3 .trans3 \
c4h g4n p4h q4u t4h t4r p4r c4r g4r b4r d4r f4r v4r b4l c4l f4l g4l p4l \
a4i a4u e4a e4i e4u o4i o4u o4e u4i \
b1b c1c d1d f1f g1g l1l m1m n1n p1p r1r s1s t1t z1z \
b1d b1j b1n b1s b1t \
c1d c1m c1n c1s c1t \
d1b d1c d1f d1j d1m d1n d1s d1t \
f1b f1c f1d f1g f1m f1n f1s f1t \
g1b g1d g1j g1m g1s g1t \
l1b l1c l1d l1f l1g l1j l1k l1m l1n l1p l1q l1r l1s l1t l1v l1z \
m1b m1c m1d m1f m1g m1l m1n m1p m1r m1s m1t m1z \
n1b n1c n1d n1f n1g n1j n1k n1l n1m n1p n1q n1r n1s n1t n1v n1z \
p1c p1d p1m p1n p1s p1t \
r1b r1c r1d r1f r1g r1j r1k r1l r1m r1n r1p r1q r1s r1t r1v r1z \
s1b s1c s1d s1f s1g s1j s1k s1l s1m s1n s1p s1q s1r s1t s1v s1z \
t1b t1c t1d t1f t1g t1m t1n t1p t1s t1v \
5tion 5sion 5ment 3teur 3trice 3log 3graph 3gram 3scope \
t4i4o s4i4o \
4e. 4es. 4ent. 4s. 4x. 4t. \
doc3u u3men men3ta pré3sen sen3ta \
re5spon e6s4p spon5sa sa5bi bi5li li5té \
ac5ces ces5si si5bi \
ar5chi chi5tec \
ty5po po5gra \
in5ter ter5na na5tio tion5al al5i i5sa \
";

/// Embedded Spanish (`es`) Knuth-Liang hyphenation patterns (strict RAE syllable rules:
/// indivisible `ch`, `ll`, `rr`, `qu`, `gu`, and stop+liquid onsets; hiatus breaks).
const SPANISH_PATTERNS: &str = "\
1b 1c 1d 1f 1g 1h 1j 1k 1l 1m 1n 1ñ 1p 1q 1r 1s 1t 1v 1w 1x 1y 1z \
2b2b 2c2c 2d2d 2f2f 2g2g 2l2l 2m2m 2n2n 2p2p 2r2r 2s2s 2t2t \
2ch 2ll 2rr 2qu 2gu c2h l2l r2r q2u \
b2l b2r c2l c2r d2r f2l f2r g2l g2r p2l p2r t2r \
1b2l 1b2r 1c2l 1c2r 1d2r 1f2l 1f2r 1g2l 1g2r 1p2l 1p2r 1t2r \
b3l2 b3r2 c3l2 c3r2 d3r2 f3l2 f3r2 g3l2 g3r2 p3l2 p3r2 t3r2 \
2b1c 2b1d 2b1f 2b1g 2b1m 2b1n 2b1p 2b1s 2b1t 2b1v \
2c1c 2c1d 2c1n 2c1t \
2d1b 2d1c 2d1f 2d1g 2d1j 2d1l 2d1m 2d1n 2d1p 2d1s 2d1t 2d1v \
2g1m 2g1n \
2l1b 2l1c 2l1d 2l1f 2l1g 2l1m 2l1n 2l1p 2l1q 2l1s 2l1t 2l1v 2l1z \
2m1b 2m1n 2m1p \
2n1b 2n1c 2n1d 2n1f 2n1g 2n1j 2n1l 2n1m 2n1p 2n1q 2n1r 2n1s 2n1t 2n1v 2n1z \
2p1c 2p1n 2p1s 2p1t \
2r1b 2r1c 2r1d 2r1f 2r1g 2r1j 2r1l 2r1m 2r1n 2r1p 2r1q 2r1s 2r1t 2r1v 2r1z \
2s1b 2s1c 2s1d 2s1f 2s1g 2s1l 2s1m 2s1n 2s1p 2s1q 2s1r 2s1t 2s1v \
2t1l 2t1m 2t1n \
2x1c 2x1p 2x1t \
a1a a1e a1o e1a e1e e1o o1a o1e o1o \
í1a í1e í1o ú1a ú1e ú1o a1í a1ú e1í e1ú o1í o1ú \
2b. 2c. 2d. 2f. 2g. 2h. 2j. 2l. 2m. 2n. 2p. 2r. 2s. 2t. 2x. 2y. 2z. \
.a2 .e2 .i2 .o2 .u2 .á2 .é2 .í2 .ó2 .ú2 \
do5cu cu5men men5ta ta5ción \
in5ter ter5na na5cio cio5nal \
ac5ce ce5si si5bi bi5li li5dad \
es5pe pe5ci ci5fi fi5ca \
";

/// Embedded Italian (`it`) Knuth-Liang hyphenation patterns (indivisible `ch`, `gh`, `gn`, `gl`,
/// `sc`, s-impura clusters, geminate splits `bb`/`cc`/`ll`/`mm`/`nn`/`pp`/`rr`/`ss`/`tt`).
const ITALIAN_PATTERNS: &str = "\
1b 1c 1d 1f 1g 1h 1l 1m 1n 1p 1q 1r 1s 1t 1v 1z \
c2h g2h g2n g2l s2c q2u \
1c2h 1g2h 1g2n 1g2l 1s2c 1q2u \
b2l b2r c2l c2r d2r f2l f2r g2r p2l p2r t2r v2r \
1b2l 1b2r 1c2l 1c2r 1d2r 1f2l 1f2r 1g2r 1p2l 1p2r 1t2r 1v2r \
1s2b 1s2d 1s2f 1s2g 1s2l 1s2m 1s2n 1s2p 1s2q 1s2r 1s2t 1s2v \
b1b c1c c1q d1d f1f g1g l1l m1m n1n p1p r1r s1s t1t v1v z1z \
2l1b 2l1c 2l1d 2l1f 2l1g 2l1m 2l1n 2l1p 2l1q 2l1s 2l1t 2l1v 2l1z \
2m1b 2m1p \
2n1b 2n1c 2n1d 2n1f 2n1g 2n1l 2n1m 2n1p 2n1q 2n1r 2n1s 2n1t 2n1v 2n1z \
2r1b 2r1c 2r1d 2r1f 2r1g 2r1l 2r1m 2r1n 2r1p 2r1q 2r1s 2r1t 2r1v 2r1z \
2b. 2c. 2d. 2f. 2g. 2h. 2l. 2m. 2n. 2p. 2r. 2s. 2t. 2v. 2z. \
.a2 .e2 .i2 .o2 .u2 \
do5cu cu5men men5ta ta5zio zio5ne \
in5ter ter5na na5zio zio5na na5le \
ac5ces ces5si si5bi bi5li li5tà \
ar5chi chi5tet tet5tu tu5ra \
";

/// Embedded Dutch (`nl`) Knuth-Liang hyphenation patterns (preserves `ch`, `sch`, `ng`, `nk`,
/// `ij`, `oe`, `eu`, `ui`, `ie`, `aa`, `ee`, `oo`, `uu` while splitting compounds and suffixes).
const DUTCH_PATTERNS: &str = "\
1b 1c 1d 1f 1g 1h 1j 1k 1l 1m 1n 1p 1q 1r 1s 1t 1v 1w 1x 1z \
c2h s2c2h n2g n2k q2u \
i2j o2e e2u u2i i2e a2a e2e o2o u2u a2u o2u e2i \
b2l b2r d2r f2l f2r g2l g2r k2l k2n k2r k2w p2l p2r s2l s2m s2n s2p s2t s2w t2r v2l v2r w2r \
1b2l 1b2r 1d2r 1f2l 1f2r 1g2l 1g2r 1k2l 1k2r 1p2l 1p2r 1t2r 1v2l 1v2r \
b1b c1c d1d f1f g1g k1k l1l m1m n1n p1p r1r s1s t1t \
2l1b 2l1d 2l1f 2l1g 2l1k 2l1m 2l1n 2l1p 2l1s 2l1t 2l1v 2l1w \
2m1b 2m1p 2m1s 2m1t \
2n1b 2n1c 2n1d 2n1f 2n1h 2n1j 2n1l 2n1m 2n1p 2n1r 2n1s 2n1t 2n1v 2n1w 2n1z \
2r1b 2r1c 2r1d 2r1f 2r1g 2r1h 2r1j 2r1k 2r1l 2r1m 2r1n 2r1p 2r1s 2r1t 2r1v 2r1w 2r1z \
2s1b 2s1d 2s1f 2s1g 2s1k 2s1v 2s1z \
2t1b 2t1d 2t1g 2t1h 2t1k 2t1l 2t1m 2t1n 2t1p 2t1s 2t1v 2t1w \
.ver5 .be5 .ge5 .ont5 .uit5 .aan5 .op5 .af5 .in5 .over5 .onder5 \
5heid 5ing 5in5gen 5lijk 5baar 5schap 5tie 5ties 5teit \
2b. 2c. 2d. 2f. 2g. 2h. 2j. 2k. 2l. 2m. 2n. 2p. 2r. 2s. 2t. 2v. 2w. 2x. 2z. \
do5cu cu5men men5ta ta5tie \
in5ter ter5na na5tio tio5na na5li li5se \
toe5gan gan5ke ke5lijk lijk5heid \
";

/// Embedded Portuguese (`pt`) Knuth-Liang hyphenation patterns (preserves `ch`, `lh`, `nh`, `qu`,
/// `gu`, splits `rr`/`ss`/`sc`/`xc`, and follows standard Lusophone syllable division).
const PORTUGUESE_PATTERNS: &str = "\
1b 1c 1d 1f 1g 1h 1j 1k 1l 1m 1n 1p 1q 1r 1s 1t 1v 1w 1x 1z \
c2h l2h n2h q2u g2u \
1c2h 1l2h 1n2h 1q2u 1g2u \
b2l b2r c2l c2r d2r f2l f2r g2l g2r p2l p2r t2r v2r \
1b2l 1b2r 1c2l 1c2r 1d2r 1f2l 1f2r 1g2l 1g2r 1p2l 1p2r 1t2r 1v2r \
r1r s1s s1c s1ç x1c c1c c1ç c1t p1t p1c b1s b1d b1j b1n b1v d1m d1v g1m g1n m1n t1m \
2l1b 2l1c 2l1d 2l1f 2l1g 2l1m 2l1n 2l1p 2l1q 2l1s 2l1t 2l1v 2l1z \
2m1b 2m1p \
2n1b 2n1c 2n1d 2n1f 2n1g 2n1j 2n1l 2n1m 2n1p 2n1q 2n1r 2n1s 2n1t 2n1v 2n1z \
2r1b 2r1c 2r1d 2r1f 2r1g 2r1j 2r1l 2r1m 2r1n 2r1p 2r1q 2r1s 2r1t 2r1v 2r1z \
2s1b 2s1d 2s1f 2s1g 2s1l 2s1m 2s1n 2s1p 2s1q 2s1r 2s1t 2s1v \
a1a a1e a1o e1a e1e e1o o1a o1e o1o \
í1a í1e í1o ú1a ú1e ú1o a1í a1ú e1í e1ú o1í o1ú \
2b. 2c. 2d. 2f. 2g. 2h. 2j. 2l. 2m. 2n. 2p. 2r. 2s. 2t. 2x. 2z. \
.a2 .e2 .i2 .o2 .u2 .á2 .é2 .í2 .ó2 .ú2 \
do5cu cu5men men5ta ta5ção \
in5ter ter5na na5cio cio5na na5li li5za za5ção \
a5ces ces5si si5bi bi5li li5da da5de \
es5pe pe5ci ci5fi fi5ca ca5ção \
";

#[cfg(test)]
mod tests {
    use super::*;

    fn hyphenated(word: &str, lang: Option<&str>, mode: HyphensMode) -> String {
        let pts = hyphenation_points(word, lang, mode);
        let mut out = String::new();
        let mut prev = 0;
        for idx in pts {
            assert!(idx > prev && idx < word.len());
            assert!(word.is_char_boundary(idx));
            out.push_str(&word[prev..idx]);
            out.push('-');
            prev = idx;
        }
        out.push_str(&word[prev..]);
        out
    }

    #[test]
    fn mode_none_never_hyphenates() {
        assert_eq!(
            hyphenation_points("internationalization", Some("en"), HyphensMode::None),
            [] as [usize; 0]
        );
        assert_eq!(
            hyphenation_points("well-known", Some("en"), HyphensMode::None),
            [] as [usize; 0]
        );
        assert_eq!(
            hyphenation_points("hy\u{00AD}phen\u{00AD}ate", Some("en"), HyphensMode::None),
            [] as [usize; 0]
        );
    }

    #[test]
    fn mode_manual_only_breaks_at_soft_and_hard_hyphens() {
        assert_eq!(
            hyphenation_points("internationalization", Some("en"), HyphensMode::Manual),
            [] as [usize; 0]
        );
        let word = "doc\u{00AD}u\u{00AD}ment";
        let pts = hyphenation_points(word, Some("en"), HyphensMode::Manual);
        assert_eq!(pts.len(), 2);
        assert_eq!(&word[..pts[0]], "doc");
        assert_eq!(&word[pts[0] + SOFT_HYPHEN.len_utf8()..pts[1]], "u");
        assert_eq!(&word[pts[1] + SOFT_HYPHEN.len_utf8()..], "ment");

        assert_eq!(
            hyphenation_points("well-known", Some("en"), HyphensMode::Manual),
            vec![5]
        );
        // Leading/trailing soft or hard hyphens must not yield 0 or word.len().
        assert_eq!(
            hyphenation_points("\u{00AD}word\u{00AD}", Some("en"), HyphensMode::Manual),
            [] as [usize; 0]
        );
        assert_eq!(
            hyphenation_points("-word-", Some("en"), HyphensMode::Manual),
            [] as [usize; 0]
        );
    }

    #[test]
    fn mode_auto_honors_explicit_soft_hyphens_over_patterns() {
        let word = "interna\u{00AD}tionalization";
        let pts = hyphenation_points(word, Some("en"), HyphensMode::Auto);
        assert_eq!(pts, vec![7]);
        assert_eq!(&word[..pts[0]], "interna");
        assert_eq!(&word[pts[0] + SOFT_HYPHEN.len_utf8()..], "tionalization");
    }

    #[test]
    fn strip_soft_hyphens_removes_all_occurrences() {
        assert_eq!(
            strip_soft_hyphens("in\u{00AD}ter\u{00AD}na\u{00AD}tion\u{00AD}al"),
            "international"
        );
        assert_eq!(strip_soft_hyphens("plain text"), "plain text");
    }

    #[test]
    fn short_words_do_not_hyphenate() {
        for word in [
            "a", "an", "cat", "the", "page", "word", "line", "code", "pdf", "data", "text", "book",
            "item", "cost",
        ] {
            assert!(
                hyphenation_points(word, Some("en"), HyphensMode::Auto).is_empty(),
                "short word '{word}' should not hyphenate, got: {}",
                hyphenated(word, Some("en"), HyphensMode::Auto)
            );
        }
    }

    #[test]
    fn english_editorial_and_financial_words_hyphenate() {
        let words = [
            "documentation",
            "internationalization",
            "typography",
            "fragmentation",
            "accessibility",
            "pagination",
            "algorithm",
            "extraordinary",
            "responsibilities",
            "conformance",
            "amortization",
            "reconciliation",
            "architecture",
            "implementation",
            "specification",
            "transformation",
            "configuration",
            "distribution",
            "optimization",
            "visualization",
            "infrastructure",
            "organization",
            "bibliography",
            "paragraph",
            "stylesheet",
            "margin",
        ];

        for word in words {
            let h = hyphenated(word, Some("en-US"), HyphensMode::Auto);
            assert!(h.contains('-'), "expected '{word}' to hyphenate, got '{h}'");
            // Verify every syllable piece preserves the original word verbatim.
            assert_eq!(h.replace('-', ""), word);
            // Verify English left_min = 2, right_min = 3.
            let parts: Vec<&str> = h.split('-').collect();
            assert!(
                parts[0].chars().count() >= 2,
                "left_min violated for '{word}' -> '{h}'"
            );
            assert!(
                parts.last().unwrap().chars().count() >= 3,
                "right_min violated for '{word}' -> '{h}'"
            );
        }

        // Spot-check key well-known hyphenation boundaries.
        assert_eq!(
            hyphenated("documentation", Some("en"), HyphensMode::Auto),
            "doc-u-men-ta-tion"
        );
        assert_eq!(
            hyphenated("fragmentation", Some("en"), HyphensMode::Auto),
            "frag-men-ta-tion"
        );
        assert_eq!(
            hyphenated("typography", Some("en"), HyphensMode::Auto),
            "ty-pog-ra-phy"
        );
        assert_eq!(
            hyphenated("pagination", Some("en"), HyphensMode::Auto),
            "pag-i-na-tion"
        );
        assert_eq!(
            hyphenated("conformance", Some("en"), HyphensMode::Auto),
            "con-for-mance"
        );
        assert_eq!(
            hyphenated("algorithm", Some("en"), HyphensMode::Auto),
            "al-go-rithm"
        );
        assert_eq!(
            hyphenated("accessibility", Some("en"), HyphensMode::Auto),
            "ac-ces-si-bil-ity"
        );
        assert_eq!(
            hyphenated("responsibilities", Some("en"), HyphensMode::Auto),
            "re-spon-si-bil-i-ties"
        );
    }

    #[test]
    fn case_insensitivity_and_punctuation_wrapping() {
        let lower = hyphenation_points("internationalization", Some("en"), HyphensMode::Auto);
        let upper = hyphenation_points("INTERNATIONALIZATION", Some("en"), HyphensMode::Auto);
        let title = hyphenation_points("Internationalization", Some("en"), HyphensMode::Auto);
        assert_ne!(lower, [] as [usize; 0]);
        assert_eq!(lower, upper);
        assert_eq!(lower, title);

        let wrapped = "(internationalization),";
        let wrapped_pts = hyphenation_points(wrapped, Some("en"), HyphensMode::Auto);
        assert_eq!(wrapped_pts.len(), lower.len());
        for (wp, lp) in wrapped_pts.iter().zip(lower.iter()) {
            assert_eq!(*wp, lp + 1);
        }
        assert_eq!(
            hyphenated(wrapped, Some("en"), HyphensMode::Auto).replace('-', ""),
            wrapped
        );
    }

    #[test]
    fn hard_hyphens_and_compound_words() {
        let wk = hyphenated("well-known", Some("en"), HyphensMode::Auto);
        assert_eq!(wk, "well--known");
        assert_eq!(
            hyphenation_points("well-known", Some("en"), HyphensMode::Auto),
            vec![5]
        );

        let compound = hyphenation_points("documentation-driven", Some("en"), HyphensMode::Auto);
        assert!(compound.contains(&14)); // right after '-'
        assert!(compound.iter().any(|&i| i < 14)); // inside "documentation"
    }

    #[test]
    fn unicode_and_multilingual_words() {
        // Multi-byte UTF-8 Turkish dotted capital I ('İ' is 2 bytes) must not panic or split mid-char.
        let tricky = "İnternationalization";
        let pts = hyphenation_points(tricky, Some("en"), HyphensMode::Auto);
        for &idx in &pts {
            assert!(tricky.is_char_boundary(idx));
            assert!(idx > 0 && idx < tricky.len());
        }

        // Accented French words.
        let fr_pts = hyphenation_points("documentation", Some("fr-FR"), HyphensMode::Auto);
        assert_ne!(fr_pts, [] as [usize; 0]);
        let fr_acc = "présentation";
        let fr_acc_pts = hyphenation_points(fr_acc, Some("fr"), HyphensMode::Auto);
        assert_ne!(fr_acc_pts, [] as [usize; 0]);
        for &idx in &fr_acc_pts {
            assert!(fr_acc.is_char_boundary(idx));
        }

        // German compound/suffixed words.
        let de_word = "Dokumentation";
        let de_pts = hyphenation_points(de_word, Some("de-DE"), HyphensMode::Auto);
        assert_ne!(de_pts, [] as [usize; 0]);
        for &idx in &de_pts {
            assert!(de_word.is_char_boundary(idx));
        }

        // Non-Latin scripts stay untouched.
        assert_eq!(
            hyphenation_points("日本語テキスト", Some("ja"), HyphensMode::Auto),
            [] as [usize; 0]
        );
        assert_eq!(
            hyphenation_points("مرحبا بالعالم", Some("ar"), HyphensMode::Auto),
            [] as [usize; 0]
        );
    }

    #[test]
    fn urls_identifiers_and_contractions_are_not_auto_hyphenated() {
        for token in [
            "https://example.com/documentation",
            "user@example.com",
            "snake_case_identifier",
            "SHA256SUM",
            "don't",
            "1234567890",
        ] {
            assert!(
                hyphenation_points(token, Some("en"), HyphensMode::Auto).is_empty(),
                "token '{token}' should not auto-hyphenate"
            );
        }
    }

    #[test]
    fn split_at_best_hyphen_fits_widest_prefix() {
        let word = "documentation"; // doc-u-men-ta-tion
        // Monospace width model: 1 char = 10pt.
        let res = split_at_best_hyphen(word, 70.0, Some("en"), HyphensMode::Auto, |s| {
            (s.chars().count() as f32) * 10.0
        });
        // "docu-" (50), "documen-" (80 > 70), "docu" -> wait: "doc-u-" is "docu-" (50 <= 70).
        // "documen-" is 80 > 70 so best fit is "docu" + "-" (50pt).
        assert_eq!(res, Some(("docu", "mentation")));

        // Too narrow for even "doc-" (40pt).
        let none = split_at_best_hyphen(word, 35.0, Some("en"), HyphensMode::Auto, |s| {
            (s.chars().count() as f32) * 10.0
        });
        assert_eq!(none, None);

        // Soft hyphen consumed cleanly from remainder and excluded from measurement.
        let soft = "hy\u{00AD}phen\u{00AD}ate";
        let mut measured = Vec::new();
        let soft_res = split_at_best_hyphen(soft, 75.0, Some("en"), HyphensMode::Manual, |s| {
            measured.push(s.to_owned());
            (s.chars().count() as f32) * 10.0
        });
        // Widest point: "hyphen" -> measured as "hyphen-" (70pt <= 75pt), remainder "ate".
        assert_eq!(soft_res, Some(("hy\u{00AD}phen", "ate")));
        assert_eq!(measured, vec!["hyphen-"]);

        // Hard hyphen does not double-append '-'.
        let mut hard_measured = Vec::new();
        let hard_res =
            split_at_best_hyphen("well-known", 50.0, Some("en"), HyphensMode::Manual, |s| {
                hard_measured.push(s.to_owned());
                (s.chars().count() as f32) * 10.0
            });
        assert_eq!(hard_res, Some(("well-", "known")));
        assert_eq!(hard_measured, vec!["well-"]);
    }

    #[test]
    fn hyphenation_is_deterministic() {
        let words = [
            "internationalization",
            "documentation",
            "fragmentation",
            "accessibility",
            "responsibilities",
        ];
        for word in words {
            let a = hyphenation_points(word, Some("en-US"), HyphensMode::Auto);
            let b = hyphenation_points(word, Some("en-US"), HyphensMode::Auto);
            assert_eq!(a, b);
        }
    }

    #[test]
    fn spanish_italian_dutch_portuguese_hyphenation() {
        let cases: &[(&str, &[&str])] = &[
            (
                "es-ES",
                &[
                    "documentación",
                    "internacional",
                    "administración",
                    "universidad",
                    "constitución",
                ],
            ),
            (
                "it-IT",
                &[
                    "documentazione",
                    "internazionale",
                    "amministrazione",
                    "università",
                    "costituzione",
                ],
            ),
            (
                "nl-NL",
                &[
                    "documentatie",
                    "internationale",
                    "administratie",
                    "universiteit",
                    "verantwoordelijkheid",
                ],
            ),
            (
                "pt-BR",
                &[
                    "documentação",
                    "internacional",
                    "administração",
                    "universidade",
                    "constituição",
                ],
            ),
        ];

        for &(lang, words) in cases {
            for &word in words {
                let pts = hyphenation_points(word, Some(lang), HyphensMode::Auto);
                assert!(
                    !pts.is_empty(),
                    "expected '{word}' ({lang}) to find hyphenation points"
                );
                for &idx in &pts {
                    assert!(
                        word.is_char_boundary(idx),
                        "split index {idx} is not a char boundary for '{word}' ({lang})"
                    );
                    assert!(idx > 0 && idx < word.len());
                }
                let joined = hyphenated(word, Some(lang), HyphensMode::Auto);
                assert_eq!(joined.replace('-', ""), word);
            }
        }
    }
}
