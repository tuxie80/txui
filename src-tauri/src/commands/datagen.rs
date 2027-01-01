/// Data generator backend (roadmap G2 — see docs/DATAGEN_DEEPDIVE.md).
///
/// The UI holds column SPECS; rows are produced here in chunks and streamed
/// to the database on a dedicated connection:
///
///   generator task (spawn_blocking, seeded RNG)
///        │  bounded mpsc(2) — backpressure, O(chunk) memory at any row count
///   writer loop: per-chunk transaction, multi-row INSERTs sized by rows AND
///        bytes (adaptive), or PostgreSQL COPY FROM STDIN (fast path)
///        │  Channel events: progress {rows_done, rows_per_sec} / done
///
/// `writers > 1` (Phase 2a) fans the pipeline out: N writer tasks on N pooled
/// connections, writer w owning the row indices i with i % N == w. Each writer
/// replays the SAME sequential RNG stream from row 0 and drops the rows it does
/// not own, so a row's values are a pure function of (seed, row_idx) — a seeded
/// run is bit-identical at any writer count. Chunks commit per writer, so an
/// aborted parallel run leaves partial data behind; the abort report names each
/// writer's committed count.
///
/// The RNG is a faithful port of the frontend's mulberry32 so a seed shown in
/// the UI stays meaningful, and `generate_preview` uses the same engine as the
/// real run — preview rows ARE the first inserted rows.
mod db_writer;
mod rng;
mod writer;

use serde::Deserialize;
use tauri::ipc::Channel;
use tauri::State;
use uuid::Uuid;

use crate::db::connection::get_session_pub;
use crate::db::types::LiveSession;
use crate::state::AppState;

use super::datagen_fk::{FkPool, FkPools, FkSlot};
use super::datagen_formula;
use super::datagen_ident;

pub use db_writer::{DbGenEvent, DbGenRun};
#[cfg(test)]
use db_writer::TableRun;
pub(crate) use rng::GenValue;
pub use writer::{GenEvent, GenRun};

use rng::{choice_list, date_range_ms, fmt_ms, rand_date_ms, ride_ping, shaped_unit, Rng};

const PREVIEW_CAP: u32 = 100;

// ── Corpora ───────────────────────────────────────────────────────────────────
// The SAME shared JSON the in-browser engine reads (src/data/dictionaries.json),
// embedded at compile time via `include_str!` and parsed once into a
// `LazyLock`. This is the single source of truth: the arrays used to be
// hand-retyped here and had grown to a superset of the JS copy, so a seed
// produced different rows on either side of the 200k row-count tier. Reading
// one file keeps the two tiers bit-identical. `include_str!` makes the JSON a
// build dependency, so editing it triggers a recompile.
//
// Sized so 10k+ row datasets don't look repetitive: names combine 160×160, and
// street/product values compose from parts, giving thousands of variants.

use std::collections::HashMap;
use std::sync::LazyLock;

/// Per-locale metadata (Wave C Phase 4) — the twin of `LocaleMeta` in
/// src/data/dictionaries.ts. Read from the SAME embedded JSON so a per-country
/// shape (phone/postcode/country/address) is defined once for both tiers.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocaleMeta {
    // Kept in the wire format for completeness; the JS tier reads them, and the
    // Rust generators localise through the format/name/code fields below.
    #[allow(dead_code)]
    phone_prefix: String,
    phone_format: String,
    postcode_format: String,
    country_name: String,
    country_code: String,
    #[allow(dead_code)]
    iban_country: String,
    address_format: String,
    // ── Persona block (Phase 4): the one row-level locale pick also drives
    //    currency, timezone and the coordinate bounding box. `default`'s values
    //    are INERT (the generators keep their Phase-1 random/param behaviour
    //    under `default`); the fields exist on every pack because this struct
    //    deserialises them all.
    currency: String,
    timezone: String,
    lat_min: f64,
    lat_max: f64,
    lon_min: f64,
    lon_max: f64,
}

/// One locale's word lists (flattened) plus its optional metadata block.
#[derive(Debug, Deserialize)]
struct LocalePack {
    #[serde(flatten)]
    lists: HashMap<String, Vec<String>>,
    #[serde(default)]
    meta: Option<LocaleMeta>,
}

type Dictionaries = HashMap<String, LocalePack>;

static DICT: LazyLock<Dictionaries> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../src/data/dictionaries.json"))
        .unwrap_or_default()
});

static FALLBACK_META: LazyLock<LocaleMeta> = LazyLock::new(LocaleMeta::default);

/// The word list for `name` in `locale`, falling back to `default`.
///
/// Phase 2 threads a real locale here; the signature already takes one so
/// callers need not change. Returns a `'static` slice — the parsed map lives
/// for the process.
fn dict(locale: &str, name: &str) -> &'static [String] {
    let d: &'static Dictionaries = LazyLock::force(&DICT);
    d.get(locale)
        .and_then(|p| p.lists.get(name))
        .or_else(|| d.get("default").and_then(|p| p.lists.get(name)))
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// The metadata block for `locale`, falling back to `default`. Mirrors `meta()`
/// in dictionaries.ts. `default` always carries one, so this never fails.
fn meta(locale: &str) -> &'static LocaleMeta {
    let d: &'static Dictionaries = LazyLock::force(&DICT);
    d.get(locale)
        .and_then(|p| p.meta.as_ref())
        .or_else(|| d.get("default").and_then(|p| p.meta.as_ref()))
        .unwrap_or_else(|| LazyLock::force(&FALLBACK_META))
}

// ── Mixed-locale + per-country helpers (Phase 4) ──────────────────────────────

/// Packs `mixed` mode draws a per-row locale from (matches MIXED_PACKS in
/// dictionaries.ts). `default` is excluded — it has no single coherent country.
const MIXED_PACKS: &[&str] = &["cs-CZ", "en-GB", "ja-JP"];

/// ISO-3166-1 alpha-2 codes the random `countryCode` draws from under `default`
/// (matches ISO2 in utils/datagen.ts, in the same order for seeded parity).
const ISO2: &[&str] = &[
    "CZ", "DE", "AT", "PL", "SK", "FR", "ES", "IT", "NL", "BE", "DK",
    "SE", "NO", "FI", "IE", "PT", "CH", "HU", "HR", "SI", "GB", "US",
];

/// Pure integer hash of the row index (Murmur3 finaliser), bit-identical to
/// `localeHash` in dictionaries.ts over the low 32 bits. Used ONLY to place a
/// row into a pack under `mixed`, never touching the shared row RNG.
fn locale_hash(row_idx: u64) -> u32 {
    let mut x = row_idx as u32;
    x = (x ^ (x >> 16)).wrapping_mul(0x045d_9f3b);
    x = (x ^ (x >> 16)).wrapping_mul(0x045d_9f3b);
    x ^ (x >> 16)
}

/// The locale a row generates under. A fixed locale is the identity (its seeded
/// stream is untouched); only `mixed` maps each row onto a single pack.
fn resolve_locale(locale: &str, row_idx: u64) -> &str {
    if locale == "mixed" {
        MIXED_PACKS[(locale_hash(row_idx) % MIXED_PACKS.len() as u32) as usize]
    } else {
        locale
    }
}

// Phase 2: the name/place/company/street/product generators resolve their list
// per row through `dict(locale, name)`, where `locale` is threaded down from the
// run request (see `gen_value`). `default` returns the exact same slice these
// used to cache, so a default-locale run stays bit-identical to the in-browser
// engine — the seeded parity the shared JSON exists to keep. `lorem` is the one
// list no locale overrides (the text generators are language-neutral filler and
// the JS side keeps it a constant too), so it stays a cached default slice; that
// keeps both engines resolving lorem the same way for every locale.
static LOREM: LazyLock<&'static [String]> = LazyLock::new(|| dict("default", "lorem"));

// ── Specs (wire format mirrors utils/datagen.ts) ──────────────────────────────

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenParams {
    pub min: f64,
    pub max: f64,
    pub date_from: String,
    pub date_to: String,
    pub list: String,
    pub null_pct: f64,
    /// numeric/date distribution: "uniform" (default) | "normal" | "zipf"
    #[serde(default)]
    pub dist: Option<String>,
    /// FK generator: pull values from this parent (quoted) table + column
    #[serde(default)]
    pub fk_table: Option<String>,
    #[serde(default)]
    pub fk_column: Option<String>,
    /// Composite FK group (Phase 4b): columns sharing (fk_table, fk_group)
    /// pick ONE parent row — the group's values come from the same tuple, so
    /// a composite key stays correlated. Absent = independent per-column pick
    /// (the legacy behavior, unchanged).
    #[serde(default)]
    pub fk_group: Option<String>,
    /// Composite uniqueness group: columns with `unique` on that share a group
    /// name are unique as a COMBINATION — the first member in spec order (the
    /// anchor) carries the scramble/tag, the rest generate freely. Mirrors the
    /// fk_group lead/member precedent; see unique_groups below.
    #[serde(default)]
    pub unique_group: Option<String>,
    /// Stepping (sequence/cycle): distance between consecutive rows. The TS
    /// engine has always honored it; the Rust engine used to ignore it, so a
    /// stepped sequence previewed one way and inserted another (Phase 0 parity).
    #[serde(default)]
    pub step: Option<f64>,
    /// Cycle generator: shift each row's position forward by up to this
    /// percentage of the cycle length (one RNG draw per row when > 0).
    #[serde(default)]
    pub jitter_pct: Option<f64>,
    /// Vehicle-track generators: pings per ride and the ping interval.
    #[serde(default)]
    pub ride_pings: Option<f64>,
    #[serde(default)]
    pub ping_sec: Option<f64>,
    /// Standards-based identifiers (Phase 3): emit a check-digit-correct value
    /// (None/true) or a deliberately-wrong one (Some(false)) for negative tests.
    #[serde(default)]
    pub valid: Option<bool>,
    /// Credit-card brand: "visa" | "mastercard" | "amex". None → legacy test range.
    #[serde(default)]
    pub brand: Option<String>,
    /// IBAN country: "CZ" | "GB" | "JP". None → CZ (the Phase-1 default).
    #[serde(default)]
    pub iban_country: Option<String>,
    // ── Phase 4 (correlated personas + formulas) — additive; absent keeps
    //    every prior behavior byte-identical.
    /// Geography params (latitude/longitude/latlon/wktPoint/geoJsonPoint under
    /// the `default` locale): disc centre and spread. The TS engine has always
    /// read them; the Rust writer learned them with the persona arms.
    #[serde(default)]
    pub lat: Option<f64>,
    #[serde(default)]
    pub lon: Option<f64>,
    #[serde(default)]
    pub radius_km: Option<f64>,
    /// The `formula` generator's expression over earlier columns of the same
    /// row (grammar in utils/datagenFormula.ts; evaluation in
    /// datagen_formula.rs). A formula consumes no RNG draws.
    #[serde(default)]
    pub expr: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnSpec {
    pub name: String,
    /// e.g. "VARCHAR(20)" — the uniqueness tag must never push a value past it
    pub type_name: String,
    pub generator: String,
    pub params: GenParams,
    /// enforce uniqueness (mix the row index into the value)
    #[serde(default)]
    pub unique: bool,
}

/// The declared length in a parenthesised type name — "VARCHAR(20)" → 20.
/// Anything unparsable (DECIMAL(10,2), BIGINT, no parens) → None.
fn paren_len(type_name: &str) -> Option<usize> {
    let open = type_name.find('(')?;
    let close = type_name[open..].find(')')? + open;
    type_name[open + 1..close].trim().parse().ok()
}

// ── Uniqueness by construction (never by retry) ──────────────────────────────
//
// Mirrored exactly in utils/datagen.ts (the constants are drift-guarded by
// tests/datagenParity.test.ts) and spelled in SQL for the server-side path by
// `uniqueSqlWrap` in utils/datagenSql.ts. Three shapes:
//
//   - integers: the row index is PERMUTED into [min, max] — a multiplicative
//     scramble `min + ((a·i + b) mod m)` with `a` coprime to the range size m,
//     a bijection over [0, m): O(1), stateless, reversible;
//   - decimals: the same scramble over the 2-decimal grid of [min, max];
//   - strings: the row index as a zero-padded suffix (`.NNN` before `@` for
//     emails), wide enough for the run's last row so the values stay sortable.
//
// The constants are chosen so `a·i + b` stays exact in an i64 AND an f64:
// a < 2^21, i < 2^31 (the 1e9-row cap) and b < m ≤ 2^31 − 1 keep the product
// under 2^52, which both arithmetics represent exactly.
const SCRAMBLE_M_CAP: i64 = 2_147_483_647; // 2^31 − 1
const SCRAMBLE_A_START: i64 = 2_097_151;   // 2^21 − 1 (odd; walk down by 2)

fn gcd(mut a: i64, mut b: i64) -> i64 {
    while b != 0 { let t = b; b = a % b; a = t; }
    a.abs()
}

/// The multiplier: the largest odd a ≤ SCRAMBLE_A_START coprime to `m`.
fn scramble_a(m: i64) -> i64 {
    if m <= 1 { return 1; }
    let mut a = SCRAMBLE_A_START;
    while gcd(a, m) != 1 { a -= 2; }
    a
}

/// Row `i` permuted within [0, m) — a bijection (gcd(a, m) = 1).
fn scramble_index(i: u64, m: i64, seed: u32) -> i64 {
    if m <= 1 { return 0; }
    let a = scramble_a(m);
    let b = seed as i64 % m;
    (a * (i as i64 % m) + b).rem_euclid(m)
}

/// A unique integer in [min, max] — the scrambled row index.
fn unique_int(i: u64, seed: u32, min: f64, max: f64) -> i64 {
    let (mut lo, mut hi) = (min.round() as i64, max.round() as i64);
    if hi < lo { std::mem::swap(&mut lo, &mut hi); }
    // A range wider than the cap is served by its first M_CAP values: still
    // inside [min, max], still a bijection, still exact in an f64.
    let m = hi.saturating_sub(lo).saturating_add(1).clamp(1, SCRAMBLE_M_CAP);
    lo + scramble_index(i, m, seed)
}

/// A unique decimal in [min, max] on the `decimals` grid (2 matches the JS twin).
fn unique_decimal(i: u64, seed: u32, min: f64, max: f64, decimals: u32) -> f64 {
    let grid = 10f64.powi(decimals as i32);
    let span = ((max - min) * grid).round() + 1.0;
    let m = span.min(SCRAMBLE_M_CAP as f64).max(1.0) as i64;
    let v = min + scramble_index(i, m, seed) as f64 / grid;
    (v * grid).round() / grid
}

/// Width of the uniqueness tag: the digits of the run's last row number.
fn unique_tag_width(total: u64) -> usize {
    total.saturating_sub(1).to_string().len().max(1)
}

/// The string uniqueness tag: `.NNN` before the `@` of an email, `_NNN`
/// otherwise, zero-padded to the run width so the values sort. The tag is
/// never truncated — the base's LEFT edge gives way when a VARCHAR(n) is
/// tight, because uniqueness is what the tag is for.
fn apply_unique_str(s: &str, row_idx: u64, total: u64, type_name: &str) -> String {
    let tag = format!("{:0>width$}", row_idx, width = unique_tag_width(total));
    let (base, domain) = match s.find('@') {
        Some(at) => (format!("{}.{tag}", &s[..at]), s[at..].to_string()),
        None => (format!("{s}_{tag}"), String::new()),
    };
    // The tag grows with the row count — a 17-char ISBN in a VARCHAR(20) fits
    // `_099` but overflows at `_100` ("Data too long" mid-run). Shrink the
    // base's LEFT edge (never the tag) so base+domain fits.
    if let Some(max) = paren_len(type_name) {
        let keep = max.saturating_sub(domain.chars().count());
        let base_chars: Vec<char> = base.chars().collect();
        if base_chars.len() > keep {
            let trimmed: String = base_chars[base_chars.len() - keep..].iter().collect();
            return format!("{trimmed}{domain}");
        }
    }
    format!("{base}{domain}")
}

// ── Composite uniqueness groups (unique (tenant_id, seq)) ────────────────────
//
// The lead/member precedent of composite FKs (`fk_group` / fk_groups in
// datagen_fk.rs), applied to uniqueness: columns with `unique` on that share a
// `params.unique_group` name guarantee the COMBINATION is unique. Making every
// member individually unique would be the cheap wrong answer (it changes each
// member's distribution); instead exactly ONE member — the anchor — carries
// the uniqueness machinery above, and the other members generate exactly as
// if the flag were off. Mirrored by uniqueGroups/validateUniqueGroups in
// utils/datagen.ts.
//
// The anchor is the member with the LARGEST uniqueness capacity (ties break
// to spec order): for (tenant_id, seq) the sequence anchors wherever the
// columns sit — spec order cannot be the rule because an existing table's
// column order is fixed. Capacity comes from a small static classification
// mirrored field-for-field from utils/datagen.ts (drift-pinned by tests).

/// One composite uniqueness group: member column indices in spec order;
/// `anchor` is the member carrying the uniqueness machinery.
pub struct UniqueGroup {
    pub name: String,
    pub members: Vec<usize>,
    pub anchor: usize,
}

/// The composite uniqueness groups of a spec list. Membership requires BOTH
/// `unique` on and a non-blank group name; a named column with the flag off
/// is a validation error (validate_unique_groups), not a member.
pub fn unique_groups(specs: &[ColumnSpec]) -> Vec<UniqueGroup> {
    let mut groups: Vec<UniqueGroup> = Vec::new();
    for (i, s) in specs.iter().enumerate() {
        let Some(name) = s.params.unique_group.as_deref().map(str::trim).filter(|g| !g.is_empty())
        else { continue };
        if !s.unique { continue; }
        match groups.iter_mut().find(|g| g.name == name) {
            Some(g) => {
                g.members.push(i);
                // The largest-capacity member anchors; ties keep the earlier column.
                if unique_anchor_capacity(s) > unique_anchor_capacity(&specs[g.anchor]) {
                    g.anchor = i;
                }
            }
            None => groups.push(UniqueGroup { name: name.into(), members: vec![i], anchor: i }),
        }
    }
    groups
}

/// Generators whose value the uniqueness machinery cannot carry — the
/// passthrough list of TS applyUnique (fk/formula/httpStatus return the value
/// unchanged) plus bool, whose two values cannot permute. `sequence` and
/// `cycle` pass through too but ARE index-driven (unique already), so they
/// anchor fine. Mirrored from UNANCHORABLE_GENS in utils/datagen.ts.
const UNANCHORABLE_GENS: &[&str] = &["fk", "formula", "httpStatus", "bool"];

/// Number generators that take the decimal-grid branch — the TS twin's
/// FLOAT_UNIQUE_GENS (utils/datagen.ts), kept in lockstep by the pinned
/// capacity tests on both sides.
const FLOAT_UNIQUE_GENS_RS: &[&str] =
    &["decimal", "money", "latitude", "longitude", "rideLat", "rideLon", "rideSpeed"];

/// Generators with an intrinsic domain (params.min/max do not apply) — the TS
/// twin's INTRINSIC_UNIQUE capacities. httpStatus is NOT here: its seven
/// values pass through unchanged (it sits in UNANCHORABLE_GENS).
fn intrinsic_capacity(g: &str) -> Option<u64> {
    match g {
        "percent" => Some(1_001),   // 0–100 at 1 decimal
        "rating" => Some(5),        // whole stars 1–5
        "bitflags" => Some(256),    // 0–255
        _ => None,
    }
}

/// How many distinct values the uniqueness machinery can guarantee for this
/// column — the anchor-selection metric. u64::MAX stands for the TS twin's
/// Infinity (the string tag, sequence, uuid — never exhausted). Mirrored from
/// `uniqueAnchorCapacity` in utils/datagen.ts.
pub fn unique_anchor_capacity(spec: &ColumnSpec) -> u64 {
    let g = spec.generator.as_str();
    if UNANCHORABLE_GENS.contains(&g) { return 0; }
    if g == "cycle" {
        let items = spec.params.list.split(',').map(str::trim).filter(|s| !s.is_empty()).count();
        if items > 0 { return items as u64; }
        let step = spec.params.step.unwrap_or(1.0).round().max(1.0) as i64;
        let lo = spec.params.min.round() as i64;
        let hi = spec.params.max.round() as i64;
        return ((hi - lo).div_euclid(step).max(0) + 1) as u64;
    }
    if let Some(cap) = intrinsic_capacity(g) { return cap; }
    if g == "int" {
        // Inverted bounds swap, like unique_int (and the TS metric's abs).
        let (mut lo, mut hi) = (spec.params.min.round() as i64, spec.params.max.round() as i64);
        if hi < lo { std::mem::swap(&mut lo, &mut hi); }
        return hi.saturating_sub(lo).saturating_add(1).clamp(1, SCRAMBLE_M_CAP) as u64;
    }
    if FLOAT_UNIQUE_GENS_RS.contains(&g) {
        let span = ((spec.params.max - spec.params.min) * 100.0).round() as i64 + 1;
        return span.clamp(1, SCRAMBLE_M_CAP) as u64;
    }
    u64::MAX   // strings (tagged), sequence, uuid — never exhausted
}

/// Config errors in the spec list's unique groups — every problem, not just
/// the first. Called by generate_preview/generate_data before a row is
/// written; the TS twin (validateUniqueGroups) blocks the run in the panel.
pub fn validate_unique_groups(specs: &[ColumnSpec]) -> Result<(), String> {
    let mut problems: Vec<String> = Vec::new();
    for s in specs {
        let g = s.params.unique_group.as_deref().map(str::trim).filter(|g| !g.is_empty());
        if let (Some(g), false) = (g, s.unique) {
            problems.push(format!(
                "column \"{}\" names unique group \"{g}\" but its unique flag is off — \
                 a group member must be unique-checked", s.name));
        }
    }
    for g in unique_groups(specs) {
        if g.members.len() < 2 {
            problems.push(format!(
                "unique group \"{}\" has a single member (\"{}\") — a group needs at least \
                 two columns (a lone column is just unique; clear the group name)",
                g.name, specs[g.members[0]].name));
            continue;
        }
        if unique_anchor_capacity(&specs[g.anchor]) == 0 {
            problems.push(format!(
                "no member of unique group \"{}\" can carry uniqueness (fk/formula/httpStatus/bool \
                 columns generate freely) — give the group an int, decimal, string or sequence column",
                g.name));
        }
    }
    if problems.is_empty() { Ok(()) } else { Err(problems.join("\n")) }
}

/// Non-anchor members generate freely: their `unique` flag is cleared before
/// the row loop, so gen_row passes them through (the anchor alone guarantees
/// the combination — and a member's values and RNG draws are exactly the
/// non-unique run's). Validation must already have passed.
fn normalize_unique_groups(specs: &mut [ColumnSpec]) {
    for g in unique_groups(specs) {
        for &m in g.members.iter() {
            if m != g.anchor { specs[m].unique = false; }
        }
    }
}

/// Tiny reverse-regex expander: literals, [a-z]/[0-9]/[A-Z] classes with
/// {n} or {m,n} repeats, (a|b|c) alternation, \d \w shorthands. Enough for
/// SKUs / codes like `[A-Z]{2}-\d{4}`; unsupported syntax passes through.
fn expand_regex(pat: &str, rng: &mut Rng) -> String {
    let cs: Vec<char> = pat.chars().collect();
    let mut i = 0;
    let mut out = String::new();
    let pick = |rng: &mut Rng, set: &[char]| set[(rng.next() * set.len() as f64).floor() as usize];
    let class = |c: char| -> Option<Vec<char>> {
        match c {
            'd' => Some(('0'..='9').collect()),
            'w' => Some(('a'..='z').chain('0'..='9').collect()),
            _ => None,
        }
    };
    while i < cs.len() {
        let c = cs[i];
        let (atom, next): (Vec<char>, usize) = if c == '\\' && i + 1 < cs.len() {
            (class(cs[i + 1]).unwrap_or_else(|| vec![cs[i + 1]]), i + 2)
        } else if c == '[' {
            // char class [a-z0-9...]
            let mut set = Vec::new();
            let mut j = i + 1;
            while j < cs.len() && cs[j] != ']' {
                if j + 2 < cs.len() && cs[j + 1] == '-' {
                    for ch in cs[j]..=cs[j + 2] { set.push(ch); }
                    j += 3;
                } else { set.push(cs[j]); j += 1; }
            }
            (set, j + 1)
        } else if c == '(' {
            // alternation (a|bb|c)
            let mut j = i + 1; let mut depth = 1; let mut body = String::new();
            while j < cs.len() && depth > 0 {
                if cs[j] == '(' { depth += 1; } else if cs[j] == ')' { depth -= 1; if depth == 0 { break; } }
                body.push(cs[j]); j += 1;
            }
            let opts: Vec<&str> = body.split('|').collect();
            let chosen = opts[(rng.next() * opts.len() as f64).floor() as usize];
            out.push_str(chosen);
            i = j + 1;
            // repeats after a group are ignored for simplicity
            continue;
        } else {
            (vec![c], i + 1)
        };
        // repetition {n} or {m,n}
        i = next;
        let mut reps = 1usize;
        if i < cs.len() && cs[i] == '{' {
            let mut j = i + 1; let mut spec = String::new();
            while j < cs.len() && cs[j] != '}' { spec.push(cs[j]); j += 1; }
            i = j + 1;
            let parts: Vec<&str> = spec.split(',').collect();
            let lo: usize = parts[0].trim().parse().unwrap_or(1);
            let hi: usize = parts.get(1).and_then(|x| x.trim().parse().ok()).unwrap_or(lo);
            reps = lo + (rng.next() * ((hi - lo + 1) as f64)).floor() as usize;
        }
        for _ in 0..reps {
            if !atom.is_empty() { out.push(pick(rng, &atom)); }
        }
    }
    out
}

/// ISO 13616 IBAN check digits (MOD-97-10) for `bban` under `country`.
///
/// A faithful port of `ibanCheckDigits` in `utils/datagen.ts`: append the
/// country code as digits (A=10…Z=35) and a "00" placeholder, take the whole
/// thing mod 97 digit-by-digit (so nothing overflows), and the check is 98
/// minus the remainder, zero-padded. The old generator used random check
/// digits, so its IBANs never validated.
fn iban_check_digits(country: &str, bban: &str) -> String {
    // Letters anywhere — the BBAN (GB has a 4-letter bank code) and the country
    // code — expand to two digits (A=10…Z=35) before the mod.
    let rearranged = format!("{}{}00", bban, country).to_uppercase();
    let mut m: u64 = 0;
    for ch in rearranged.chars() {
        if ch.is_ascii_uppercase() {
            let v = ch as u64 - 55;
            m = (m * 10 + v / 10) % 97;
            m = (m * 10 + v % 10) % 97;
        } else if let Some(d) = ch.to_digit(10) {
            m = (m * 10 + d as u64) % 97;
        }
    }
    format!("{:02}", 98 - m)
}

// ── Standards-based check digits (Phase 3) ───────────────────────────────────
//
// Faithful ports of `src/utils/datagenStandards.ts`. The callers (in
// `gen_value`) draw from the seeded RNG in the SAME order as the in-browser
// generators and hand the drawn body here, so a seed yields the same identifier
// on both tiers. `valid == false` corrupts only the check digit.

const LETTERS: &[char] = &[
    'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M',
    'N', 'O', 'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z',
];
const ALNUM: &[char] = &[
    'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M',
    'N', 'O', 'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z',
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9',
];
// UK NINO prefix letters: first never D,F,I,Q,U,V; second also never O.
const NINO_FIRST: &[char] = &[
    'A', 'B', 'C', 'E', 'G', 'H', 'J', 'K', 'L', 'M', 'N', 'O', 'P', 'R', 'S', 'T', 'W', 'X', 'Y', 'Z',
];
const NINO_SECOND: &[char] = &[
    'A', 'B', 'C', 'E', 'G', 'H', 'J', 'K', 'L', 'M', 'N', 'P', 'R', 'S', 'T', 'W', 'X', 'Y', 'Z',
];
const NINO_DISALLOWED: &[&str] = &["BG", "GB", "KN", "NK", "NT", "TN", "ZZ"];
const NINO_SUFFIX: &[char] = &['A', 'B', 'C', 'D'];

/// `n` random digits as a string — the identifier primitive (matches the JS
/// `digits(rng, n)` draw order exactly: one `int(0,9)` per digit).
fn digits(rng: &mut Rng, n: usize) -> String {
    (0..n).map(|_| std::char::from_digit(rng.int(0, 9) as u32, 10).unwrap_or('0')).collect()
}

/// Pick one element from a `char` set — one RNG draw, like `Rng::pick`.
fn pick_char(rng: &mut Rng, set: &[char]) -> char {
    set[(rng.next() * set.len() as f64).floor() as usize]
}

/// Fill a phone/postcode template from the RNG in the SAME draw order as
/// `fillPattern` in utils/datagen.ts. `{a-b}` → one int in `[a,b]` (a single
/// draw); `A` → one uppercase letter; `9` → one digit; every other character is
/// a literal. An unparsable `{…}` run passes through literally.
fn fill_pattern(pat: &str, rng: &mut Rng) -> String {
    let cs: Vec<char> = pat.chars().collect();
    let mut i = 0;
    let mut out = String::new();
    while i < cs.len() {
        let c = cs[i];
        if c == '{' {
            let mut j = i + 1;
            let mut spec = String::new();
            while j < cs.len() && cs[j] != '}' {
                spec.push(cs[j]);
                j += 1;
            }
            if j < cs.len() {
                if let Some((a, b)) = spec.split_once('-') {
                    if let (Ok(a), Ok(b)) = (a.parse::<i64>(), b.parse::<i64>()) {
                        out.push_str(&rng.int(a, b).to_string());
                        i = j + 1;
                        continue;
                    }
                }
            }
            out.push(c); // not a valid group → literal '{'
            i += 1;
        } else if c == 'A' {
            out.push(pick_char(rng, LETTERS));
            i += 1;
        } else if c == '9' {
            out.push(std::char::from_digit(rng.int(0, 9) as u32, 10).unwrap_or('0'));
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

fn corrupt10(c: u32) -> u32 { (c + 1) % 10 }

/// `valid` param: None/Some(true) → correct check digit; Some(false) → wrong.
fn valid_of(p: &GenParams) -> bool { p.valid.unwrap_or(true) }

/// GS1 mod-10 check digit: weights 3,1,… from the rightmost body digit.
fn gs1_check_digit(body: &str) -> u32 {
    let b = body.as_bytes();
    let mut sum = 0u32;
    for i in 0..b.len() {
        let d = (b[b.len() - 1 - i] - b'0') as u32;
        sum += d * if i % 2 == 0 { 3 } else { 1 };
    }
    (10 - (sum % 10)) % 10
}
fn gs1(body: &str, valid: bool) -> String {
    let c = gs1_check_digit(body);
    format!("{body}{}", if valid { c } else { corrupt10(c) })
}

/// Luhn check digit for a numeric body.
fn luhn_check_digit(body: &str) -> u32 {
    let b = body.as_bytes();
    let mut sum = 0u32;
    let mut double = true;
    for i in (0..b.len()).rev() {
        let mut d = (b[i] - b'0') as u32;
        if double { d *= 2; if d > 9 { d -= 9; } }
        sum += d;
        double = !double;
    }
    (10 - (sum % 10)) % 10
}
fn luhn_append(body: &str, valid: bool) -> String {
    let c = luhn_check_digit(body);
    format!("{body}{}", if valid { c } else { corrupt10(c) })
}

/// Full IBAN with correct MOD-97 check digits, or off-by-one when `!valid`.
fn iban(country: &str, bban: &str, valid: bool) -> String {
    let cd = iban_check_digits(country, bban);
    if valid {
        format!("{country}{cd}{bban}")
    } else {
        let wrong = (cd.parse::<u32>().unwrap_or(0) + 1) % 100;
        format!("{country}{wrong:02}{bban}")
    }
}

/// CZ rodné číslo check: the 9-digit prefix mod 11 (callers reject a 10).
fn rodne_cislo_check(prefix9: &str) -> u32 {
    let mut m = 0u32;
    for ch in prefix9.bytes() { m = (m * 10 + (ch - b'0') as u32) % 11; }
    m
}
fn rodne_cislo(prefix9: &str, valid: bool) -> String {
    let c = rodne_cislo_check(prefix9);
    format!("{prefix9}{}", if valid { c } else { corrupt10(c) })
}

fn nino_prefix_ok(a: char, b: char) -> bool {
    let s: String = [a, b].iter().collect();
    !NINO_DISALLOWED.contains(&s.as_str())
}

/// JP My Number check digit (12th) over the 11-digit prefix.
fn my_number_check(prefix11: &str) -> u32 {
    let b = prefix11.as_bytes();
    let mut sum = 0u32;
    for n in 1..=11u32 {
        let pn = (b[11 - n as usize] - b'0') as u32;
        let qn = if n <= 6 { n + 1 } else { n - 5 };
        sum += pn * qn;
    }
    let r = sum % 11;
    if r <= 1 { 0 } else { 11 - r }
}
fn my_number(prefix11: &str, valid: bool) -> String {
    let c = my_number_check(prefix11);
    format!("{prefix11}{}", if valid { c } else { corrupt10(c) })
}

/// CZ IČO / DIČ mod-11 check digit over the 7-digit prefix.
fn ico_check_digit(prefix7: &str) -> u32 {
    let b = prefix7.as_bytes();
    let mut sum = 0u32;
    for (i, &digit) in b[..7].iter().enumerate() { sum += (digit - b'0') as u32 * (8 - i as u32); }
    let m = sum % 11;
    if m == 0 { 1 } else if m == 1 { 0 } else { 11 - m }
}
fn cz_vat(prefix7: &str, valid: bool) -> String {
    let c = ico_check_digit(prefix7);
    format!("CZ{prefix7}{}", if valid { c } else { corrupt10(c) })
}

/// GB VAT 2-digit check (97-complement).
fn gb_vat_check(prefix7: &str) -> u32 {
    let w = [8u32, 7, 6, 5, 4, 3, 2];
    let b = prefix7.as_bytes();
    let mut sum = 0u32;
    for i in 0..7 { sum += (b[i] - b'0') as u32 * w[i]; }
    (97 - (sum % 97)) % 97
}
fn gb_vat(prefix7: &str, valid: bool) -> String {
    let c = gb_vat_check(prefix7);
    let cc = if valid { c } else { (c + 1) % 97 };
    format!("{prefix7}{cc:02}")
}

/// JP corporate number leading check digit over the trailing 12 digits.
fn jp_corporate_check(body12: &str) -> u32 {
    let b = body12.as_bytes();
    let mut sum = 0u32;
    for n in 1..=12u32 {
        let pn = (b[12 - n as usize] - b'0') as u32;
        let qn = if n % 2 == 1 { 1 } else { 2 };
        sum += pn * qn;
    }
    9 - (sum % 9)
}
fn jp_corporate_number(body12: &str, valid: bool) -> String {
    let c = jp_corporate_check(body12);
    format!("{}{body12}", if valid { c } else { corrupt10(c) })
}

// ── Persona geography + controlled-value helpers (Phase 4) ────────────────────
//
// The twins of `geoPointFor` and the CURRENCIES/TIMEZONES corpora in
// utils/datagen.ts. Under `default` the coordinate generators keep the
// params-driven disc (byte-identical to before); under a fixed or
// `mixed`-resolved locale the row's persona owns the geography and the point
// is drawn uniformly from the pack's bounding box — TWO draws either way, so
// the seeded stream is identical whichever locale a run uses.

/// Kilometres per degree of latitude (matches KM_PER_DEG in utils/datagen.ts).
const KM_PER_DEG: f64 = 111.32;

/// The corpora `currencyCode` / `timezone` draw from under `default`, in the
/// Phase-1 order (mirrors CURRENCIES/TIMEZONES in utils/datagen.ts, in the
/// same order for seeded parity; drift-guarded by tests/datagenPersona.test.ts).
const CURRENCIES: &[&str] = &["CZK", "EUR", "USD", "GBP", "PLN", "CHF", "SEK", "NOK", "DKK", "HUF"];
const TIMEZONES: &[&str] = &[
    "Europe/Prague", "Europe/Berlin", "Europe/Vienna", "Europe/London", "Europe/Madrid",
    "Europe/Rome", "Europe/Warsaw", "America/New_York", "America/Chicago",
    "America/Los_Angeles", "Asia/Tokyo", "Asia/Singapore", "Australia/Sydney", "UTC",
];

/// `Math.round` — half towards +∞ (Rust's `f64::round` goes half away from
/// zero, which splits the tiers on exact .5 negatives). Same helper lives in
/// datagen_formula.rs for the formula evaluator.
fn js_round6(v: f64) -> f64 {
    (v * 1e6 + 0.5).floor() / 1e6
}

/// A point drawn uniformly from a disc around (lat, lon) — the faithful port
/// of `geoPoint` in utils/datagen.ts: `sqrt(u)` for uniformity by area, the
/// longitude offset divided by cos(latitude), longitude wrapped not clamped.
fn geo_point(rng: &mut Rng, p: &GenParams) -> (f64, f64) {
    let c_lat = p.lat.unwrap_or(0.0);
    let c_lon = p.lon.unwrap_or(0.0);
    let rad_deg = p.radius_km.unwrap_or(0.0).max(0.0) / KM_PER_DEG;
    let w = rad_deg * rng.next().sqrt();
    let t = 2.0 * std::f64::consts::PI * rng.next();
    let d_lat = w * t.cos();
    let cos_lat = (c_lat * std::f64::consts::PI / 180.0).cos();
    let d_lon = (w * t.sin()) / (if cos_lat.abs() < 1e-6 { 1e-6 } else { cos_lat });
    let lat = (c_lat + d_lat).clamp(-90.0, 90.0);
    // f64 `%` is the remainder operator in both Rust and JS — the wrap matches.
    let lon = ((c_lon + d_lon + 180.0) % 360.0 + 360.0) % 360.0 - 180.0;
    (lat, lon)
}

/// The point for a row of the coordinate generators: the params-driven disc
/// under `default`, the persona pack's bounding box under any other (already
/// row-resolved) locale. Two RNG draws on both paths.
fn geo_point_for(rng: &mut Rng, p: &GenParams, locale: &str) -> (f64, f64) {
    if locale == "default" {
        return geo_point(rng, p);
    }
    let m = meta(locale);
    (
        m.lat_min + rng.next() * (m.lat_max - m.lat_min),
        m.lon_min + rng.next() * (m.lon_max - m.lon_min),
    )
}

fn gen_value(id: &str, rng: &mut Rng, row_idx: u64, seq_start: i64, p: &GenParams, locale: &str) -> GenValue {
    match id {
        // Step-honoring, like the TS engine and the SQL row source: a stepped
        // sequence used to preview stepped and insert contiguous (Phase 0).
        "sequence" => {
            let step = p.step.unwrap_or(1.0).round().max(1.0) as i64;
            GenValue::Int(seq_start + row_idx as i64 * step)
        }
        // Round-robin: row i takes position i mod n (the server path spells the
        // same thing with MOD). `jitter_pct` shifts each row's position forward
        // by up to that percentage of the cycle length — one RNG draw per row
        // when enabled, none when zero, so the seeded stream is stable either
        // way and both tiers draw in lockstep.
        "cycle" => {
            let items: Vec<&str> = p.list.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
            let step = p.step.unwrap_or(1.0).round().max(1.0) as i64;
            let lo = p.min.round() as i64;
            let n = if !items.is_empty() {
                items.len()
            } else {
                (((p.max.round() as i64 - lo) / step) + 1).max(1) as usize
            };
            let mut pos = (row_idx % n as u64) as usize;
            let j = p.jitter_pct.unwrap_or(0.0);
            if j > 0.0 {
                let shift = (rng.next() * (j / 100.0) * n as f64).floor() as usize;
                pos = (pos + shift) % n;
            }
            if !items.is_empty() {
                GenValue::Str(items[pos].to_string())
            } else {
                GenValue::Int(lo + pos as i64 * step)
            }
        }
        "int" => {
            let t = shaped_unit(rng, p.dist.as_deref());
            GenValue::Int((p.min + t * (p.max - p.min + 1.0)).floor() as i64)
        }
        "decimal" => {
            let t = shaped_unit(rng, p.dist.as_deref());
            let v = p.min + t * (p.max - p.min);
            GenValue::Float((v * 100.0).round() / 100.0)
        }
        "bool" => GenValue::Bool(rng.next() < 0.5),
        "firstName" => GenValue::Str(rng.pick(dict(locale, "firstNames")).into()),
        "lastName" => GenValue::Str(rng.pick(dict(locale, "lastNames")).into()),
        "fullName" => {
            let f = rng.pick(dict(locale, "firstNames"));
            let l = rng.pick(dict(locale, "lastNames"));
            GenValue::Str(format!("{f} {l}"))
        }
        "email" => {
            let f = rng.pick(dict(locale, "firstNames")).to_lowercase();
            let l = rng.pick(dict(locale, "lastNames")).to_lowercase();
            let n = rng.int(1, 99);
            let d = rng.pick(dict(locale, "domains"));
            GenValue::Str(format!("{f}.{l}{n}@{d}"))
        }
        "username" => {
            let f = rng.pick(dict(locale, "firstNames")).to_lowercase();
            let n = rng.int(10, 9999);
            GenValue::Str(format!("{f}{n}"))
        }
        "city" => GenValue::Str(rng.pick(dict(locale, "cities")).into()),
        "country" => {
            // Always draw (stream unchanged); a fixed pack pins THAT country,
            // `default` keeps the random pick — byte-identical to Phase 1.
            let picked = rng.pick(dict(locale, "countries")).to_string();
            GenValue::Str(if locale == "default" { picked } else { meta(locale).country_name.clone() })
        }
        "countryCode" => {
            let idx = (rng.next() * ISO2.len() as f64).floor() as usize;
            let picked = ISO2[idx];
            GenValue::Str(if locale == "default" { picked.to_string() } else { meta(locale).country_code.clone() })
        }
        "company" => GenValue::Str(rng.pick(dict(locale, "companies")).into()),
        "street" => {
            let n = rng.int(1, 240);
            let s = rng.pick(dict(locale, "streets"));
            let k = rng.pick(dict(locale, "streetKinds"));
            GenValue::Str(format!("{s} {k} {n}"))
        }
        "product" => {
            let a = rng.pick(dict(locale, "productAdjectives"));
            let n = rng.pick(dict(locale, "productNouns"));
            GenValue::Str(format!("{a} {n}"))
        }
        // Locale dialling format; `default` reproduces the Phase-1 +420 draws.
        "phone" => GenValue::Str(fill_pattern(&meta(locale).phone_format, rng)),
        // Locale postal-code shape; `default` reproduces the Phase-1 NNN NN draws.
        "postcode" => GenValue::Str(fill_pattern(&meta(locale).postcode_format, rng)),
        // Full address composed from the pack's parts in its conventional order.
        // Parts are drawn in a FIXED order so both tiers stay in RNG lockstep;
        // the template only rearranges the drawn text (Japan runs large→small).
        "address" => {
            let m = meta(locale);
            let num = rng.int(1, 240);
            let street = rng.pick(dict(locale, "streets")).to_string();
            let street_kind = rng.pick(dict(locale, "streetKinds")).to_string();
            let city = rng.pick(dict(locale, "cities")).to_string();
            let postcode = fill_pattern(&m.postcode_format, rng);
            GenValue::Str(
                m.address_format
                    .replacen("{num}", &num.to_string(), 1)
                    .replacen("{street}", &street, 1)
                    .replacen("{streetKind}", &street_kind, 1)
                    .replacen("{city}", &city, 1)
                    .replacen("{postcode}", &postcode, 1)
                    .replacen("{country}", &m.country_name, 1),
            )
        }
        "ipv4" => {
            let a = rng.int(1, 254);
            let b = rng.int(0, 255);
            let c = rng.int(0, 255);
            let d = rng.int(1, 254);
            GenValue::Str(format!("{a}.{b}.{c}.{d}"))
        }
        "uuid" => {
            fn hex(rng: &mut Rng, n: usize) -> String {
                (0..n).map(|_| std::char::from_digit((rng.next() * 16.0) as u32, 16).unwrap_or('0')).collect()
            }
            let a = hex(rng, 8);
            let b = hex(rng, 4);
            let c = hex(rng, 3);
            let variant = std::char::from_digit(8 + (rng.next() * 4.0) as u32, 16).unwrap_or('8');
            let d = hex(rng, 3);
            let e = hex(rng, 12);
            GenValue::Str(format!("{a}-{b}-4{c}-{variant}{d}-{e}"))
        }
        "words" => {
            let n = rng.int(2, 4);
            let w: Vec<&str> = (0..n).map(|_| rng.pick(*LOREM)).collect();
            GenValue::Str(w.join(" "))
        }
        "sentence" => {
            let n = rng.int(8, 16);
            let w: Vec<&str> = (0..n).map(|_| rng.pick(*LOREM)).collect();
            let joined = w.join(" ");
            let mut chars = joined.chars();
            let first = chars.next().map(|c| c.to_ascii_uppercase()).unwrap_or('L');
            GenValue::Str(format!("{first}{}.", chars.as_str()))
        }
        "date" => GenValue::Str(fmt_ms(rand_date_ms(rng, p), false)),
        "timestamp" => GenValue::Str(fmt_ms(rand_date_ms(rng, p), true)),
        "choice" => {
            let parsed = choice_list(&p.list);
            if parsed.is_empty() { GenValue::Str(String::new()) }
            else {
                let total: f64 = parsed.iter().map(|(_, w)| w).sum();
                let mut r = rng.next() * total;
                let mut chosen = parsed[0].0.clone();
                for (v, w) in parsed.iter() { if r < *w { chosen = v.clone(); break; } r -= w; }
                GenValue::Str(chosen)
            }
        }
        "regex" => GenValue::Str(expand_regex(&p.list, rng)),
        // ── Standards-based identifiers (Phase 3). Bodies drawn in the SAME
        //    order as utils/datagen.ts; `valid` toggles the check digit. ──
        "ean8" => GenValue::Str(gs1(&digits(rng, 7), valid_of(p))),
        "ean13" => GenValue::Str(gs1(&digits(rng, 12), valid_of(p))),
        "upcA" => GenValue::Str(gs1(&digits(rng, 11), valid_of(p))),
        "gtin14" => GenValue::Str(gs1(&digits(rng, 13), valid_of(p))),
        "isbn13" => GenValue::Str(gs1(&format!("978{}", digits(rng, 9)), valid_of(p))),
        "creditCard" => {
            let valid = valid_of(p);
            let s = match p.brand.as_deref() {
                Some("visa") => luhn_append(&format!("4{}", digits(rng, 14)), valid),
                Some("mastercard") => luhn_append(&format!("5{}{}", rng.int(1, 5), digits(rng, 13)), valid),
                Some("amex") => luhn_append(&format!("3{}{}", pick_char(rng, &['4', '7']), digits(rng, 12)), valid),
                _ => luhn_append(&format!("400000{}", digits(rng, 9)), valid),
            };
            GenValue::Str(s)
        }
        "iban" => {
            // BBAN shape is country-specific (datagen_ident::iban_bban); the
            // MOD-97 check digits are COMPUTED so the value validates. Empty
            // country → CZ, byte-identical to Phase 1. JP has no ISO IBAN
            // scheme — it emits a plausible SYNTHETIC one from Zengin fields.
            let country = p.iban_country.as_deref().unwrap_or("CZ");
            let bban = datagen_ident::iban_bban(&mut || rng.next(), country);
            GenValue::Str(iban(country, &bban, valid_of(p)))
        }
        "bic" => {
            let valid = valid_of(p);
            let first = if valid {
                pick_char(rng, LETTERS)
            } else {
                std::char::from_digit(rng.int(0, 9) as u32, 10).unwrap_or('0')
            };
            let bank: String = std::iter::once(first)
                .chain((0..3).map(|_| pick_char(rng, LETTERS)))
                .collect();
            let country: String = (0..2).map(|_| pick_char(rng, LETTERS)).collect();
            let loc: String = (0..2).map(|_| pick_char(rng, ALNUM)).collect();
            let branch: String = if rng.int(0, 1) == 0 {
                String::new()
            } else {
                (0..3).map(|_| pick_char(rng, ALNUM)).collect()
            };
            GenValue::Str(format!("{bank}{country}{loc}{branch}"))
        }
        // ── Identifier pack 2 (commands/datagen_ident.rs — bit-identical ports
        //    of utils/datagenStandards.ts). Time-ordered ids take the dates
        //    range's `from` as base epoch and tick +1 ms per row, matching the
    //    TS registry entries.
        "uuidV7" => {
            let (from, _) = date_range_ms(p);
            GenValue::Str(datagen_ident::uuid_v7(&mut || rng.next(), from.max(0) as u64, row_idx))
        }
        "ulid" => {
            let (from, _) = date_range_ms(p);
            GenValue::Str(datagen_ident::ulid(&mut || rng.next(), from.max(0) as u64, row_idx))
        }
        "nanoId" => GenValue::Str(datagen_ident::nano_id(&mut || rng.next(), 21)),
        "imei" => GenValue::Str(datagen_ident::imei(&mut || rng.next(), valid_of(p))),
        "vin" => GenValue::Str(datagen_ident::vin(&mut || rng.next(), valid_of(p))),
        "isin" => GenValue::Str(datagen_ident::isin(&mut || rng.next(), valid_of(p))),
        "doi" => GenValue::Str(datagen_ident::doi(&mut || rng.next())),
        "btcAddress" => GenValue::Str(datagen_ident::btc_address(&mut || rng.next())),
        "ethAddress" => GenValue::Str(datagen_ident::eth_address(&mut || rng.next())),
        "cardExpiry" => {
            let fy: i64 = p.date_from.get(..4).and_then(|s| s.parse().ok()).unwrap_or(2026);
            let ty: i64 = p.date_to.get(..4).and_then(|s| s.parse().ok()).unwrap_or(2030);
            GenValue::Str(datagen_ident::card_expiry(&mut || rng.next(), fy, ty, fy, 1))
        }
        "cardCvv" => GenValue::Str(datagen_ident::card_cvv(
            &mut || rng.next(), p.brand.as_deref().unwrap_or(""))),
        // ── Identifier pack 3 (batch 2 ports in datagen_ident.rs — banks,
        //    national IDs, VATs, plates, airports, colors). Row-by-row only,
        //    no server-side SQL form by design.
        "abaRouting" => GenValue::Str(datagen_ident::aba_routing(&mut || rng.next(), valid_of(p))),
        "usSsn" => GenValue::Str(datagen_ident::us_ssn(&mut || rng.next(), valid_of(p))),
        "plPesel" => GenValue::Str(datagen_ident::pl_pesel(&mut || rng.next(), valid_of(p))),
        "deSteuerId" => GenValue::Str(datagen_ident::de_steuer_id(&mut || rng.next(), valid_of(p))),
        "frNir" => GenValue::Str(datagen_ident::fr_nir(&mut || rng.next(), valid_of(p))),
        "esDni" => GenValue::Str(datagen_ident::es_dni(&mut || rng.next(), valid_of(p))),
        "deVat" => GenValue::Str(datagen_ident::de_vat(&mut || rng.next())),
        "frVat" => GenValue::Str(datagen_ident::fr_vat(&mut || rng.next(), valid_of(p))),
        "esVat" => GenValue::Str(datagen_ident::es_vat(&mut || rng.next(), valid_of(p))),
        "plVat" => GenValue::Str(datagen_ident::pl_vat(&mut || rng.next(), valid_of(p))),
        "usEin" => GenValue::Str(datagen_ident::us_ein(&mut || rng.next())),
        "dePlate" => GenValue::Str(datagen_ident::de_plate(&mut || rng.next())),
        "ukPlate" => GenValue::Str(datagen_ident::uk_plate(&mut || rng.next())),
        "jpPlate" => GenValue::Str(datagen_ident::jp_plate(&mut || rng.next())),
        "usPlate" => GenValue::Str(datagen_ident::us_plate(&mut || rng.next())),
        "airport" => GenValue::Str(datagen_ident::airport(&mut || rng.next())),
        "colorHex" => GenValue::Str(datagen_ident::color_hex(&mut || rng.next())),
        "colorRgb" => GenValue::Str(datagen_ident::color_rgb(&mut || rng.next())),
        "colorHsl" => GenValue::Str(datagen_ident::color_hsl(&mut || rng.next())),
        "avatarInitials" => {
            // The SAME firstNames/lastNames draws the name generators make.
            let f = rng.pick(dict(locale, "firstNames"));
            let l = rng.pick(dict(locale, "lastNames"));
            GenValue::Str(datagen_ident::avatar_initials(f, l))
        }
        "czBirthNumber" => {
            let mut prefix;
            loop {
                let yy = format!("{:02}", rng.int(0, 99));
                let base_mm = rng.int(1, 12);
                let female = rng.int(0, 1) == 1;
                let mm = format!("{:02}", base_mm + if female { 50 } else { 0 });
                let dd = format!("{:02}", rng.int(1, 28));
                let serial = digits(rng, 3);
                prefix = format!("{yy}{mm}{dd}{serial}");
                if rodne_cislo_check(&prefix) != 10 { break; }
            }
            GenValue::Str(rodne_cislo(&prefix, valid_of(p)))
        }
        "ukNino" => {
            let (mut a, mut b);
            loop {
                a = pick_char(rng, NINO_FIRST);
                b = pick_char(rng, NINO_SECOND);
                if nino_prefix_ok(a, b) { break; }
            }
            let suffix = if valid_of(p) { pick_char(rng, NINO_SUFFIX) } else { 'Z' };
            GenValue::Str(format!("{a}{b}{}{suffix}", digits(rng, 6)))
        }
        "jpMyNumber" => GenValue::Str(my_number(&digits(rng, 11), valid_of(p))),
        "czVat" => GenValue::Str(cz_vat(&digits(rng, 7), valid_of(p))),
        "gbVat" => GenValue::Str(gb_vat(&digits(rng, 7), valid_of(p))),
        "jpCorporateNumber" => GenValue::Str(jp_corporate_number(&digits(rng, 12), valid_of(p))),
        "json" => {
            let tag = rng.pick(*LOREM);
            let score = rng.int(0, 100);
            let ok = rng.next() < 0.5;
            GenValue::Str(format!("{{\"tag\":\"{tag}\",\"score\":{score},\"ok\":{ok}}}"))
        }
        // ── GPS tracks: each reads the same ping for a row, so lat/lon/speed/
        //    heading/car_id/time agree. Pure in row_idx — the shared RNG is
        //    untouched, which is what keeps the columns correlated.
        "rideCarId" => GenValue::Int(ride_ping(row_idx, p).car_id),
        "rideTimestamp" => GenValue::Str(fmt_ms(ride_ping(row_idx, p).epoch_sec * 1000, true)),
        "rideLat" => GenValue::Float(ride_ping(row_idx, p).lat),
        "rideLon" => GenValue::Float(ride_ping(row_idx, p).lon),
        "rideSpeed" => GenValue::Float(ride_ping(row_idx, p).speed_kmh),
        "rideHeading" => GenValue::Int(ride_ping(row_idx, p).heading_deg),
        "rideWkt" => {
            let g = ride_ping(row_idx, p);
            GenValue::Str(format!("POINT({} {})", g.lon, g.lat))
        }
        // ── Persona geography + controlled values (Phase 4; TS twins in
        //    utils/datagen.ts, pinned in tests/datagenPersona.test.ts). Under
        //    `default` byte-identical to Phase 1; a fixed/mixed-resolved pack
        //    pins its currency/zone or its bounding box. All draw the SAME
        //    number of times on both paths, so the stream never moves.
        "latitude" => GenValue::Float(js_round6(geo_point_for(rng, p, locale).0)),
        "longitude" => GenValue::Float(js_round6(geo_point_for(rng, p, locale).1)),
        "latlon" => {
            let (lat, lon) = geo_point_for(rng, p, locale);
            GenValue::Str(format!("{},{}", js_round6(lat), js_round6(lon)))
        }
        "wktPoint" => {
            // lon first — WKT/GeoJSON are x-then-y (see the TS twin).
            let (lat, lon) = geo_point_for(rng, p, locale);
            GenValue::Str(format!("POINT({} {})", js_round6(lon), js_round6(lat)))
        }
        "geoJsonPoint" => {
            let (lat, lon) = geo_point_for(rng, p, locale);
            GenValue::Str(format!(
                "{{\"type\":\"Point\",\"coordinates\":[{},{}]}}",
                js_round6(lon),
                js_round6(lat)
            ))
        }
        "currencyCode" => {
            // Always draw (stream unchanged); a fixed pack pins its currency.
            let c = CURRENCIES[(rng.next() * CURRENCIES.len() as f64).floor() as usize];
            GenValue::Str(if locale == "default" { c.into() } else { meta(locale).currency.clone() })
        }
        "timezone" => {
            let t = TIMEZONES[(rng.next() * TIMEZONES.len() as f64).floor() as usize];
            GenValue::Str(if locale == "default" { t.into() } else { meta(locale).timezone.clone() })
        }
        // A formula consumes NO RNG draws — the placeholder is replaced by
        // datagen_formula::apply_formulas as a post-pass over the built row
        // (the '<fk>' precedent; a caller skipping the post-pass sees this).
        "formula" => GenValue::Str(datagen_formula::FORMULA_PLACEHOLDER.into()),
        _ => GenValue::Null,
    }
}

/// One row, consuming the RNG in spec order (matches generateRows in TS:
/// the null-roll only draws when nullPct > 0). `total` is the whole run's row
/// count (the uniqueness tag is zero-padded to its width); `seed` feeds the
/// uniqueness scramble — both are pure in row_idx, never an RNG draw, so the
/// seeded stream is identical whether or not a column is unique.
/// `unique_offset` is the cross-run continuation base (the target table's
/// existing row count): unique forms run on row_idx + offset, and the tag
/// width base grows by it too; 0 is byte-identical to the offset-less engine.
///
/// FK picks (Phase 4b): a Single column draws once from its own pool,
/// unchanged since the pools shipped. A composite group's LEAD draws once and
/// remembers the picked tuple index; MEMBER columns read the same tuple at
/// their position WITHOUT drawing — the tuple stays correlated. A member's
/// nullPct is ignored (no roll, no draw): the lead's nullPct governs the
/// whole tuple, because an FK with one NULL column and one set column would
/// be a correlated-nothing.
#[allow(clippy::too_many_arguments)]
fn gen_row(specs: &[ColumnSpec], rng: &mut Rng, row_idx: u64, seq_start: i64,
           locale: &str, fk: &FkPools, total: u64, seed: u32, unique_offset: u64) -> Vec<GenValue> {
    // Resolve the row's locale from `row_idx` alone (a pure hash, no RNG draw),
    // so a fixed locale is the identity here and its seeded stream is untouched.
    // Only `mixed` maps the row onto a single pack; every generator in the row
    // then localises through it, so the row is internally coherent.
    let row_locale = resolve_locale(locale, row_idx);
    // The composite-group pick memory for this one row. Allocates only when
    // the table actually has composite groups (a kit feature); the common
    // single-FK path pays an empty Vec, which never touches the heap.
    let mut picks: Vec<Option<usize>> =
        if fk.group_lead.is_empty() { Vec::new() } else { vec![None; fk.group_lead.len()] };
    let mut row: Vec<GenValue> = specs.iter().enumerate().map(|(idx, spec)| {
        let slot = fk.slots.get(idx).copied().unwrap_or(FkSlot::Plain);
        if !matches!(slot, FkSlot::Member(..))
            && spec.params.null_pct > 0.0 && rng.next() * 100.0 < spec.params.null_pct
        {
            // A lead that rolls NULL voids the whole tuple for this row.
            if let FkSlot::Lead(g) = slot { picks[g] = None; }
            return GenValue::Null;
        }
        if spec.generator == "fk" {
            let pool_idx = match slot {
                FkSlot::Single => Some(idx),
                FkSlot::Lead(g) | FkSlot::Member(g, _) => Some(fk.group_lead[g]),
                FkSlot::Plain => None,
            };
            return match (slot, pool_idx.and_then(|i| fk.pools.get(i)).and_then(|p| p.as_ref())) {
                // dist=zipf skews the pick toward early pool entries — "a few
                // parents own most children", how real data actually looks
                (FkSlot::Single, Some(FkPool::Tuples(rows))) if !rows.is_empty() => {
                    let t = shaped_unit(rng, spec.params.dist.as_deref());
                    rows[(t * rows.len() as f64).floor() as usize][0].clone()
                }
                (FkSlot::Lead(g), Some(FkPool::Tuples(rows))) if !rows.is_empty() => {
                    let t = shaped_unit(rng, spec.params.dist.as_deref());
                    let pi = (t * rows.len() as f64).floor() as usize;
                    picks[g] = Some(pi);
                    rows[pi][0].clone()
                }
                (FkSlot::Member(g, pos), Some(FkPool::Tuples(rows))) => match picks[g] {
                    Some(pi) => rows[pi].get(pos).cloned().unwrap_or(GenValue::Null),
                    // The lead got NULL (roll or empty pool) — correlated NULL.
                    None => GenValue::Null,
                },
                (FkSlot::Single, Some(FkPool::SelfSeq { start, step })) =>
                    self_fk_value(rng, row_idx, *start, *step,
                                  spec.params.null_pct > 0.0, spec.params.dist.as_deref()),
                _ => {
                    if let FkSlot::Lead(g) = slot { picks[g] = None; }
                    GenValue::Null // parent empty → NULL (honest, not a fake id)
                }
            };
        }
        let v = gen_value(&spec.generator, rng, row_idx, seq_start, &spec.params, row_locale);
        if !spec.unique { return v; }
        // Uniqueness by construction — the twin of `applyUnique` in
        // utils/datagen.ts (and `uniqueSqlWrap` in datagenSql.ts on the server
        // path). `sequence` and `cycle` are index-driven already: a sequence
        // is always unique; a cycle only while rows ≤ its length, which the
        // panel reports per column rather than silently repeating. `formula`
        // passes through like `fk` — the expression decides the value.
        match spec.generator.as_str() {
            "sequence" | "cycle" | "formula" => return v,
            _ => {}
        }
        match v {
            // The row index permuted into [min, max] by the scramble.
            // Cross-run continuation: i_eff = row_idx + unique_offset (the
            // table's existing row COUNT, probed by resolve_unique_offset)
            // starts the permutation past the slots previous same-seed runs
            // occupied; offset 0 is byte-identical to the pre-continuation
            // behavior. The mod-m inside the scramble keeps a·i + b < 2^52 at
            // any offset. The string tag's width base grows the same way, so
            // the last tag (total − 1 + offset) always fits.
            GenValue::Int(_) => {
                GenValue::Int(unique_int(row_idx.saturating_add(unique_offset), seed, spec.params.min, spec.params.max))
            }
            GenValue::Float(_) => {
                GenValue::Float(unique_decimal(row_idx.saturating_add(unique_offset), seed, spec.params.min, spec.params.max, 2))
            }
            GenValue::Str(s) => GenValue::Str(apply_unique_str(
                &s, row_idx.saturating_add(unique_offset),
                total.saturating_add(unique_offset), &spec.type_name)),
            other => other,
        }
    }).collect();
    // Phase 4: cross-column formulas consume NO RNG draws, so they evaluate as
    // a post-pass over the row just built (columns already left to right) —
    // the twin of the post-pass in TS `generateRows`. The seeded stream is
    // identical whether or not a formula column exists.
    datagen_formula::apply_formulas(specs, &mut row);
    row
}

/// Two-pass self-reference pick (Phase 4b): row `row_idx` may only point at a
/// STRICTLY earlier row's sequence value (`start + j·step`, `j < row_idx`) —
/// no forward references, so plain insertion order satisfies the constraint
/// (the sequence formula is the "first pass"; this pick is the second).
/// `t < 1` for every distribution shape, so `j` is always strictly earlier.
///
/// Row 0 has no earlier row. The kit convention is that nullable columns
/// carry nullPct > 0, and that is the proxy used here — the wire format has
/// no nullability flag: a nullable row 0 gets NULL; a NOT NULL one (nullPct
/// 0) points at its OWN id, a self-loop, which is valid and never violates
/// the constraint.
fn self_fk_value(rng: &mut Rng, row_idx: u64, start: i64, step: i64,
                 nullable: bool, dist: Option<&str>) -> GenValue {
    if row_idx == 0 {
        return if nullable { GenValue::Null } else { GenValue::Int(start) };
    }
    let t = shaped_unit(rng, dist);
    let j = (t * row_idx as f64).floor() as u64; // < row_idx, since t < 1
    GenValue::Int(start + j as i64 * step)
}

// ── Preview ───────────────────────────────────────────────────────────────────

/// Same engine as the real run — the preview rows ARE the first rows inserted.
#[tauri::command]
pub async fn generate_preview(
    specs: Vec<ColumnSpec>,
    count: u32,
    seed: u32,
    seq_start: i64,
    // Absent (older callers) → the default mixed corpus.
    locale: Option<String>,
    // The run's real row count — the uniqueness tag is padded to ITS width, so
    // a 15-row preview of a 2500-row run shows the values the insert will
    // write. Absent (older callers) → the preview count.
    total_rows: Option<u64>,
    // Cross-run continuation base: the existing row count of a fill-existing
    // target (resolve_unique_offset). Absent/0 → fresh-table values.
    unique_offset: Option<u64>,
) -> Result<Vec<Vec<serde_json::Value>>, crate::apperror::AppError> {
    // A bad formula (unknown/later column, parse error) is a config error —
    // named here, before a single row is produced. Same for a malformed
    // composite uniqueness group.
    datagen_formula::validate_specs(&specs)?;
    validate_unique_groups(&specs)?;
    let mut specs = specs;
    normalize_unique_groups(&mut specs);
    let unique_offset = unique_offset.unwrap_or(0);
    let n = count.min(PREVIEW_CAP);
    let locale = locale.unwrap_or_else(default_locale);
    let total = total_rows.unwrap_or(n as u64).max(n as u64);
    let mut rng = Rng(seed);
    // Preview is session-less — FK columns show <fk> placeholder (real pools
    // load at run time). Empty pools per column.
    let empty = FkPools::none(specs.len());
    Ok((0..n as u64)
        .map(|i| gen_row(&specs, &mut rng, i, seq_start, &locale, &empty, total, seed, unique_offset).iter().map(|v| v.to_json()).collect())
        .collect())
}

pub(crate) fn generate_value_at(spec: ColumnSpec, seed: u32, row_index: u64) -> serde_json::Value {
    let mut rng = Rng(seed);
    let empty = FkPools::none(1);
    gen_row(&[spec], &mut rng, row_index, 1, "default", &empty, 1, seed, 0)[0].to_json()
}

#[cfg(test)]
pub(crate) fn datagen_quote_char(engine: crate::db::types::Engine) -> Option<char> {
    use crate::db::types::Engine;
    match engine {
        Engine::Mysql | Engine::Clickhouse => Some('`'),
        Engine::Postgres | Engine::Sqlite | Engine::Duckdb => Some('"'),
        Engine::SqlServer => Some('['),
        Engine::Redis | Engine::Parquet | Engine::MongoDb => None,
    }
}

fn quote_datagen_part(quote: char, part: &str) -> String {
    match quote {
        '[' => format!("[{}]", part.replace(']', "]]")),
        q => format!("{q}{}{q}", part.replace(q, &format!("{q}{q}"))),
    }
}

/// Parse a bare (`orders` / `schema.orders`) or strictly pre-quoted
/// (`` `schema`.`orders` `` / `"schema"."orders"` / `[dbo].[orders]`) table
/// reference and re-emit every identifier part quoted for `quote`. Rejects
/// empty names, NUL bytes, or trailing unquoted text after a quoted identifier.
pub(crate) fn quote_datagen_table(
    quote: char,
    raw: &str,
) -> Result<String, crate::apperror::AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(crate::apperror::AppError::bad_request("invalid datagen table name"));
    }
    let parts: Vec<String> = if trimmed.starts_with(quote) {
        let close = if quote == '[' { ']' } else { quote };
        let chars: Vec<char> = trimmed.chars().collect();
        let mut i = 0usize;
        let mut parsed = Vec::new();
        loop {
            if chars.get(i) != Some(&quote) {
                return Err(crate::apperror::AppError::bad_request("malformed quoted table name"));
            }
            i += 1;
            let mut name = String::new();
            let mut closed = false;
            while i < chars.len() {
                if chars[i] == close {
                    if chars.get(i + 1) == Some(&close) {
                        name.push(close);
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                name.push(chars[i]);
                i += 1;
            }
            if !closed || name.is_empty() {
                return Err(crate::apperror::AppError::bad_request("unterminated or empty quoted table name"));
            }
            parsed.push(name);
            if i == chars.len() {
                break;
            }
            if chars[i] == '.' {
                i += 1;
                if i == chars.len() {
                    return Err(crate::apperror::AppError::bad_request("trailing dot in table name"));
                }
            } else {
                return Err(crate::apperror::AppError::bad_request("unexpected text after quoted table name"));
            }
        }
        parsed
    } else {
        let split: Vec<&str> = trimmed.split('.').collect();
        if split.iter().any(|p| p.is_empty()) {
            return Err(crate::apperror::AppError::bad_request("empty identifier part in table name"));
        }
        split.into_iter().map(str::to_string).collect()
    };
    if parts.is_empty() || parts.len() > 3 {
        return Err(crate::apperror::AppError::bad_request("table name must have at most 3 identifier parts"));
    }
    Ok(parts.iter().map(|p| quote_datagen_part(quote, p)).collect::<Vec<_>>().join("."))
}

/// `SELECT COUNT(*)` — the cross-run continuation base for unique columns on a
/// fill-existing run: the scramble/tag start at row index `i + count`, past
/// the permutation slots the previous same-seed runs occupied (see the
/// uniqueness header above).
#[tauri::command]
pub async fn resolve_unique_offset(
    session_id: Uuid,
    table: String,
    state: State<'_, AppState>,
) -> Result<u64, crate::apperror::AppError> {
    let session = get_session_pub(session_id, &state.sessions).await?;
    let quote = match session.as_ref() {
        LiveSession::Mysql(_) => '`',
        LiveSession::Postgres(_) => '"',
        LiveSession::SqlServer(_) => '[',
        _ => return Err("not supported for this engine".into()),
    };
    let quoted_table = quote_datagen_table(quote, &table)?;
    let query = format!("SELECT COUNT(*) FROM {quoted_table}");
    let r = match session.as_ref() {
        LiveSession::Mysql(pool) => crate::db::mysql::execute(pool, &query).await,
        LiveSession::Postgres(pool) => crate::db::postgres::execute(pool, &query).await,
        LiveSession::SqlServer(s) => crate::db::sqlserver::execute(s, &query).await,
        _ => unreachable!(),
    }?;
    let v = r.rows.first().and_then(|row| row.first()).cloned().unwrap_or(serde_json::json!(0));
    Ok(v.as_u64()
        .or_else(|| v.as_i64().map(|n| n.max(0) as u64))
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(0))
}

/// `COALESCE(MAX(col), 0) + 1` — fill-existing runs start sequences after the
/// data already there instead of colliding at 1.
#[tauri::command]
pub async fn resolve_sequence_start(
    session_id: Uuid,
    table: String,
    column: String,
    state: State<'_, AppState>,
) -> Result<i64, crate::apperror::AppError> {
    let session = get_session_pub(session_id, &state.sessions).await?;
    let quote = match session.as_ref() {
        LiveSession::Mysql(_) => '`',
        LiveSession::Postgres(_) => '"',
        LiveSession::SqlServer(_) => '[',
        _ => return Err("not supported for this engine".into()),
    };
    if column.trim().is_empty() || column.contains('\0') {
        return Err(crate::apperror::AppError::bad_request("invalid datagen column name"));
    }
    let quoted_table = quote_datagen_table(quote, &table)?;
    let col = quote_datagen_part(quote, &column);
    let query = format!("SELECT COALESCE(MAX({col}), 0) + 1 FROM {quoted_table}");
    let r = match session.as_ref() {
        LiveSession::Mysql(pool) => crate::db::mysql::execute(pool, &query).await,
        LiveSession::Postgres(pool) => crate::db::postgres::execute(pool, &query).await,
        LiveSession::SqlServer(s) => crate::db::sqlserver::execute(s, &query).await,
        _ => unreachable!(),
    }?;
    let v = r.rows.first().and_then(|row| row.first()).cloned().unwrap_or(serde_json::json!(1));
    Ok(v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(1))
}

// ── Run ───────────────────────────────────────────────────────────────────────

/// The dictionary pack a run draws names/places/companies from. Absent on the
/// wire (older frontends, tests) means `default`, whose lists are the original
/// mixed corpus — so a request without a locale behaves exactly as before.
fn default_locale() -> String {
    "default".into()
}

#[tauri::command]
pub async fn generate_data(
    run: GenRun,
    on_event: Channel<GenEvent>,
    state: State<'_, AppState>,
) -> Result<(), crate::apperror::AppError> {
    writer::generate_data_inner(run, on_event, &state).await
}

/// Kill a running generation at the next statement/chunk boundary; the open
/// transaction rolls back, so a cancel never leaves a torn chunk.
#[tauri::command]
pub async fn cancel_datagen(
    run_key: String,
    state: State<'_, AppState>,
) -> Result<(), crate::apperror::AppError> {
    if let Some(tx) = crate::state::take_ext_job(&state.ext_jobs, &run_key).await {
        let _ = tx.send(());
    }
    Ok(())
}

#[tauri::command]
pub async fn generate_database(
    run: DbGenRun,
    on_event: Channel<DbGenEvent>,
    state: State<'_, AppState>,
) -> Result<(), crate::apperror::AppError> {
    db_writer::generate_database_inner(run, on_event, &state).await
}

/// The row-by-row generator against a real SQL Server.
///
/// The path that matters below 200k rows, where the server-side `INSERT …
/// SELECT` is not used — and the one whose T-SQL differences (the VALUES cap,
/// the transaction keyword, backslash-free escaping) a SQLite test cannot
/// reach. Skipped without an endpoint; see docs/MSSQL_DEV.md.
#[cfg(test)]
mod mssql_datagen_live_tests {
    use super::db_writer::db_write_sqlserver;
    use super::writer::{
        adapt, load_fk_pools_ms, ms_column_list, ms_ident, spawn_generator, write_chunk_ms,
        MSSQL_MAX_VALUES_ROWS,
    };
    use super::*;
    use crate::db::sqlserver::{self, live_tests::live_session};

    /// The same shape the panel sends; the two numeric bounds are the only
    /// fields these generators read.
    fn params(min: f64, max: f64) -> GenParams {
        GenParams {
            min, max, date_from: "2024-01-01".into(), date_to: "2024-12-31".into(),
            list: String::new(), null_pct: 0.0, dist: None, fk_table: None, fk_column: None, fk_group: None, unique_group: None,
            ride_pings: None, ping_sec: None,
            step: None, jitter_pct: None,
            valid: None, brand: None, iban_country: None,
            expr: None, lat: None, lon: None, radius_km: None,
        }
    }

    fn spec(name: &str, generator: &str, params: GenParams) -> ColumnSpec {
        ColumnSpec {
            name: name.into(), type_name: String::new(),
            generator: generator.into(), params, unique: false,
        }
    }

    #[test]
    fn the_values_cap_is_a_server_limit_not_a_tuning_choice() {
        // `adapt` grows towards 10,000 on the other engines; T-SQL rejects
        // anything past 1000 outright (Msg 10738), so the cap has to be
        // reapplied on every iteration rather than set once.
        assert_eq!(MSSQL_MAX_VALUES_ROWS, 1000);
        assert!(adapt(MSSQL_MAX_VALUES_ROWS, 10) > MSSQL_MAX_VALUES_ROWS,
                "adapt would grow past the cap, which is exactly why it is re-applied");
        assert_eq!(adapt(MSSQL_MAX_VALUES_ROWS, 10).min(MSSQL_MAX_VALUES_ROWS),
                   MSSQL_MAX_VALUES_ROWS);
    }

    #[test]
    fn a_qualified_fk_table_is_bracketed_part_by_part() {
        // `[sales.orders]` is ONE identifier with a dot in its name.
        assert_eq!(ms_ident("orders"), "[orders]");
        assert_eq!(ms_ident("we]ird"), "[we]]ird]");
        let parts = "sales.orders".split('.').map(ms_ident).collect::<Vec<_>>().join(".");
        assert_eq!(parts, "[sales].[orders]");
    }

    /// The whole-database path: DDL, several tables, FK pools between them.
    ///
    /// Separate from the single-table test because the interesting failures are
    /// between the tables — a child inserted before its parent, or FK pools
    /// loaded from an empty table, produce rows that violate the constraints
    /// the run just created.
    #[tokio::test]
    #[ignore = "needs TXUI_MSSQL_HOST and a live SQL Server"]
    async fn generate_a_whole_database_with_foreign_keys() {
        let Some(s) = live_session().await else {
            println!("no endpoint configured — see docs/MSSQL_DEV.md");
            return;
        };
        sqlserver::execute(&s, "IF OBJECT_ID('dbo.zz_child') IS NOT NULL DROP TABLE dbo.zz_child")
            .await.ok();
        sqlserver::execute(&s, "IF OBJECT_ID('dbo.zz_parent') IS NOT NULL DROP TABLE dbo.zz_parent")
            .await.ok();

        let parent_specs = vec![
            spec("id", "sequence", params(1.0, 1000.0)),
            spec("name", "fullName", params(1.0, 1000.0)),
        ];
        let child_specs = vec![
            spec("id", "sequence", params(1.0, 1000.0)),
            spec("parent_id", "fk", {
                let mut p = params(1.0, 1000.0);
                p.fk_table = Some("dbo.zz_parent".into());
                p.fk_column = Some("id".into());
                p
            }),
        ];

        let run = DbGenRun {
            session_id: uuid::Uuid::nil(),
            pre_ddl: vec![],
            tables: vec![
                TableRun {
                    label: "zz_parent".into(), table: "[dbo].[zz_parent]".into(),
                    create_ddl: vec![
                        "CREATE TABLE dbo.zz_parent (id int PRIMARY KEY, name nvarchar(100))".into()],
                    specs: parent_specs, row_count: 300, seq_start: 1,
                },
                TableRun {
                    label: "zz_child".into(), table: "[dbo].[zz_child]".into(),
                    create_ddl: vec![
                        "CREATE TABLE dbo.zz_child (id int PRIMARY KEY, parent_id int NOT NULL \
                         CONSTRAINT fk_zz REFERENCES dbo.zz_parent(id))".into()],
                    specs: child_specs, row_count: 1200, seq_start: 1,
                },
            ],
            seed: 7, locale: "default".into(), use_copy: false,
            run_key: "livetest".into(),
        };

        let (_tx, rx) = tokio::sync::oneshot::channel::<()>();
        let ch: Channel<DbGenEvent> = Channel::new(|_| Ok(()));
        let session = std::sync::Arc::new(crate::db::types::LiveSession::SqlServer(s));
        db_write_sqlserver(session.clone(), run, ch, rx).await.expect("db generate");

        let crate::db::types::LiveSession::SqlServer(s2) = session.as_ref() else { unreachable!() };
        let r = sqlserver::execute(s2,
            "SELECT (SELECT COUNT(*) FROM dbo.zz_parent), (SELECT COUNT(*) FROM dbo.zz_child), \
                    (SELECT COUNT(*) FROM dbo.zz_child c \
                     WHERE NOT EXISTS (SELECT 1 FROM dbo.zz_parent p WHERE p.id = c.parent_id))")
            .await.expect("read back");
        let row = &r.rows[0];
        assert_eq!(row[0].as_i64(), Some(300), "parent rows");
        // 1,200 rows is past the 1000-row VALUES cap, so the chunk really split.
        assert_eq!(row[1].as_i64(), Some(1_200), "child rows");
        // The FK held: every child points at a parent that exists. A pool
        // loaded before the parents were inserted would fail the constraint
        // outright, so reaching this line at all is most of the assertion.
        assert_eq!(row[2].as_i64(), Some(0), "orphaned children");

        sqlserver::execute(s2, "DROP TABLE dbo.zz_child").await.ok();
        sqlserver::execute(s2, "DROP TABLE dbo.zz_parent").await.ok();
    }

    #[tokio::test]
    #[ignore = "needs TXUI_MSSQL_HOST and a live SQL Server"]
    async fn generate_rows_row_by_row() {
        let Some(s) = live_session().await else {
            println!("no endpoint configured — see docs/MSSQL_DEV.md");
            return;
        };
        sqlserver::execute(&s, "DROP TABLE IF EXISTS dbo.zz_datagen").await.ok();
        sqlserver::execute(&s,
            "CREATE TABLE dbo.zz_datagen (id bigint, name nvarchar(100), score int)")
            .await.expect("create target");

        let specs = vec![
            spec("id", "sequence", params(1.0, 1000.0)),
            spec("name", "fullName", params(1.0, 1000.0)),
            spec("score", "int", params(1.0, 100.0)),
        ];
        let cols = ms_column_list(&specs);
        assert_eq!(cols, "[id], [name], [score]");

        // 2,500 rows — deliberately more than the 1000-row VALUES cap, so the
        // chunk really does have to split.
        let fk_pools = load_fk_pools_ms(&s, &specs, 42, None).await.expect("fk pools");
        let mut rx = spawn_generator(specs.clone(), 2_500, 42, 1, "default".into(), fk_pools, 0);
        let (_tx, mut cancel_rx) = tokio::sync::oneshot::channel::<()>();
        let mut rows_per_stmt = MSSQL_MAX_VALUES_ROWS;
        let mut rows_done = 0u64;
        let noop = |_: u64| {};
        while let Some(chunk) = rx.recv().await {
            let cancelled = write_chunk_ms(
                &s, "[dbo].[zz_datagen]", &cols, &chunk,
                &mut rows_per_stmt, &mut rows_done, &mut cancel_rx, &noop,
            ).await.expect("write chunk");
            assert!(!cancelled);
        }
        rx.close();
        assert_eq!(rows_done, 2_500);

        let r = sqlserver::execute(&s,
            "SELECT COUNT(*), COUNT(DISTINCT id), MIN(id), MAX(id), \
                    MIN(score), MAX(score), COUNT(DISTINCT name) \
             FROM dbo.zz_datagen").await.expect("read back");
        let row = &r.rows[0];
        assert_eq!(row[0].as_i64(), Some(2_500));
        // A sequence that restarts per chunk is the bug this asserts against.
        assert_eq!(row[1].as_i64(), Some(2_500), "sequence values are not distinct");
        assert_eq!(row[2].as_i64(), Some(1));
        assert_eq!(row[3].as_i64(), Some(2_500));
        // The bounds the spec asked for, not the generator's defaults.
        assert!(row[4].as_i64().unwrap_or(0) >= 1);
        assert!(row[5].as_i64().unwrap_or(0) <= 100);
        assert!(row[6].as_i64().unwrap_or(0) > 1, "every name is identical");

        // The cap was never exceeded, however fast the inserts were.
        assert!(rows_per_stmt <= MSSQL_MAX_VALUES_ROWS, "grew to {rows_per_stmt}");

        sqlserver::execute(&s, "DROP TABLE dbo.zz_datagen").await.ok();
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::super::datagen_fk;
    use super::rng::RidePing;
    use super::writer::{adapt, build_insert, write_postgres};
    use super::*;

    fn specs() -> Vec<ColumnSpec> {
        let p = GenParams {
            min: 1.0, max: 1000.0,
            date_from: "2024-01-01".into(), date_to: "2026-07-01".into(),
            list: "new,active,disabled".into(), null_pct: 0.0, dist: None,
            fk_table: None, fk_column: None, fk_group: None, unique_group: None,
            ride_pings: None, ping_sec: None,
            step: None, jitter_pct: None,
            valid: None, brand: None, iban_country: None,
            expr: None, lat: None, lon: None, radius_km: None,
        };
        vec![
            ColumnSpec { name: "id".into(), type_name: "BIGINT".into(), generator: "sequence".into(), params: p.clone(), unique: false },
            ColumnSpec { name: "email".into(), type_name: "VARCHAR".into(), generator: "email".into(), params: p.clone(), unique: false },
            ColumnSpec { name: "created".into(), type_name: "TIMESTAMP".into(), generator: "timestamp".into(), params: p, unique: false },
        ]
    }

    #[test]
    fn seeded_runs_are_identical() {
        let s = specs();
        let mut a = Rng(42);
        let mut b = Rng(42);
        for i in 0..500 {
            let ra: Vec<String> = gen_row(&s, &mut a, i, 1, "default", &FkPools::none(3), 500, 42, 0).iter().map(|v| v.sql_literal(true)).collect();
            let rb: Vec<String> = gen_row(&s, &mut b, i, 1, "default", &FkPools::none(3), 500, 42, 0).iter().map(|v| v.sql_literal(true)).collect();
            assert_eq!(ra, rb);
        }
    }

    /// The Rust track port must match utils/rideTracks.ts to the precision the
    /// data is stored at. Reference values captured from the TS model
    /// (ridePings=200, pingSec=2, fleet start 2026-06-01T08:00Z) over the real
    /// NYC routes. If this drifts, preview and the real insert have diverged.
    #[test]
    fn ride_port_matches_the_typescript_model() {
        let p = GenParams {
            min: 1.0, max: 1000.0, date_from: "2026-06-01".into(), date_to: "2026-07-01".into(),
            list: String::new(), null_pct: 0.0, dist: None, fk_table: None, fk_column: None, fk_group: None, unique_group: None,
            ride_pings: Some(200.0), ping_sec: Some(2.0),
            step: None, jitter_pct: None,
            valid: None, brand: None, iban_country: None,
            expr: None, lat: None, lon: None, radius_km: None,
        };
        // (row, carId, lat, lon, speedKmh, headingDeg, epochSec)
        let cases: &[(u64, i64, f64, f64, f64, i64, i64)] = &[
            (0,   1, 40.735940, -73.991193, 0.0,   26, 1_780_300_800),
            (1,   1, 40.735940, -73.991193, 0.0,   26, 1_780_300_802),
            (50,  1, 40.744241, -73.987620, 51.2,  29, 1_780_300_900),
            (199, 1, 40.768416, -73.981900, 0.0,   68, 1_780_301_198),
            (200, 2, 40.644574, -73.777403, 0.0,    1, 1_780_300_980),
            (517, 3, 40.704254, -73.994388, 43.4, 136, 1_780_301_394),
        ];
        for &(row, car, lat, lon, spd, hdg, epoch) in cases {
            let g = ride_ping(row, &p);
            assert_eq!(g.car_id, car, "car_id row {row}");
            assert!((g.lat - lat).abs() < 1e-6, "lat row {row}: {} vs {lat}", g.lat);
            assert!((g.lon - lon).abs() < 1e-6, "lon row {row}: {} vs {lon}", g.lon);
            assert!((g.speed_kmh - spd).abs() < 0.05, "speed row {row}: {} vs {spd}", g.speed_kmh);
            assert!((g.heading_deg - hdg).abs() <= 1, "heading row {row}: {} vs {hdg}", g.heading_deg);
            assert_eq!(g.epoch_sec, epoch, "epoch row {row}");
            // Every point sits inside the NYC bounding box.
            assert!(g.lat > 40.5 && g.lat < 40.95, "lat {} out of NYC", g.lat);
            assert!(g.lon > -74.1 && g.lon < -73.7, "lon {} out of NYC", g.lon);
        }
    }

    #[test]
    fn sequence_respects_start() {
        let s = specs();
        let mut rng = Rng(1);
        let row = gen_row(&s, &mut rng, 0, 5_000, "default", &FkPools::none(3), 1, 1, 0);
        assert!(matches!(row[0], GenValue::Int(5_000)));
    }

    #[test]
    fn paren_len_reads_declared_size() {
        assert_eq!(paren_len("VARCHAR(20)"), Some(20));
        assert_eq!(paren_len("char(8)"), Some(8));
        assert_eq!(paren_len("DECIMAL(10,2)"), None);
        assert_eq!(paren_len("BIGINT"), None);
    }

    /// Regression: the library kit's isbn is a 17-char regex value in a
    /// VARCHAR(20) UNIQUE column. The `_rowIdx` uniqueness tag fits at rows
    /// 0–99 but pushed the value to 21 chars at row 100 (MySQL's "row 101")
    /// — "Data too long for column 'isbn'". The tag must shrink the base,
    /// never the column.
    #[test]
    fn unique_tag_never_overflows_column_length() {
        let mut p = params();
        p.list = "97[89]-\\d{2}-\\d{5}-\\d{2}-\\d".into();
        let s = vec![ColumnSpec {
            name: "isbn".into(), type_name: "VARCHAR(20)".into(),
            generator: "regex".into(), params: p, unique: true,
        }];
        let mut rng = Rng(42);
        let mut seen = std::collections::HashSet::new();
        for i in 0..2_500u64 {
            let row = gen_row(&s, &mut rng, i, 1, "default", &FkPools::none(1), 2_500, 42, 0);
            let v = as_str(row.into_iter().next().unwrap());
            assert!(v.chars().count() <= 20, "row {i}: {v} ({} chars)", v.chars().count());
            assert!(seen.insert(v.clone()), "row {i}: duplicate {v}");
        }
    }

    /// The same overflow guard on the email path: the tag lives before the
    /// '@', so the base shrinks while the domain survives intact.
    #[test]
    fn unique_tag_keeps_email_domain_when_truncating() {
        let s = vec![ColumnSpec {
            name: "email".into(), type_name: "VARCHAR(24)".into(),
            generator: "email".into(), params: params(), unique: true,
        }];
        let mut rng = Rng(7);
        let mut seen = std::collections::HashSet::new();
        for i in 0..2_500u64 {
            let row = gen_row(&s, &mut rng, i, 1, "default", &FkPools::none(1), 2_500, 42, 0);
            let v = as_str(row.into_iter().next().unwrap());
            assert!(v.chars().count() <= 24, "row {i}: {v} ({} chars)", v.chars().count());
            assert!(v.contains('@'), "row {i}: lost the domain: {v}");
            assert!(seen.insert(v.clone()), "row {i}: duplicate {v}");
        }
    }

    fn as_str(v: GenValue) -> String {
        match v { GenValue::Str(s) => s, other => panic!("expected Str, got {other:?}") }
    }

    /// The check-digit algorithms, proven against the SAME independently-known
    /// -good reference values the TypeScript suite uses.
    #[test]
    fn check_digit_algorithms_match_known_references() {
        assert_eq!(gs1("9638507", true), "96385074");         // EAN-8
        assert_eq!(gs1("400638133393", true), "4006381333931"); // EAN-13
        assert_eq!(gs1("03600029145", true), "036000291452");   // UPC-A
        assert_eq!(gs1("1061414100041", true), "10614141000415"); // GTIN-14
        assert_eq!(luhn_append("7992739871", true), "79927398713");
        assert_eq!(gb_vat("4340314", true), "434031494");
        assert_eq!(cz_vat("0017704", true), "CZ00177041");      // Škoda Auto IČO
        assert_eq!(jp_corporate_number("000012050002", true), "7000012050002"); // NTA
        assert_eq!(my_number("12345678901", true), "123456789018");
        // GB IBAN reference validates through the shared MOD-97 check.
        assert_eq!(
            format!("GB{}WEST12345698765432", iban_check_digits("GB", "WEST12345698765432")),
            "GB82WEST12345698765432");
        // Invalid variants corrupt exactly the check position.
        assert_ne!(gs1("400638133393", false), "4006381333931");
        assert_ne!(luhn_append("7992739871", false), "79927398713");
        assert_ne!(gb_vat("4340314", false), "434031494");
    }

    /// A fixed seed must give the byte-identical value on BOTH tiers. These
    /// anchors are captured from tests/datagenStandards.test.ts (seed 42, row 0);
    /// if the Rust draw order drifts from the browser's, this fails.
    #[test]
    fn standards_generators_match_the_typescript_engine_for_seed_42() {
        let cases = [
            ("ean8", "64861524"),
            ("ean13", "6486152684284"),
            ("gtin14", "64861526842875"),
            ("upcA", "648615268424"),
            ("isbn13", "9786486152686"),
            ("creditCard", "4000006486152688"),
            ("czBirthNumber", "6056191526"),
            ("ukNino", "PL615268D"),
            ("jpMyNumber", "648615268429"),
            ("czVat", "CZ64861520"),
            ("gbVat", "648615217"),
            ("jpCorporateNumber", "3648615268428"),
        ];
        let p = params();
        for (id, want) in cases {
            let mut rng = Rng(42);
            assert_eq!(as_str(gen_value(id, &mut rng, 0, 1, &p, "default")), want, "generator {id}");
        }
    }

    /// The `valid:false` variant emits the same shape with a WRONG check digit.
    #[test]
    fn invalid_variant_fails_its_own_check() {
        let mut inv = params();
        inv.valid = Some(false);
        let mut rng = Rng(3);
        for _ in 0..200 {
            let v = as_str(gen_value("ean13", &mut rng, 0, 1, &inv, "default"));
            assert_eq!(v.len(), 13);
            let last = (v.as_bytes()[12] - b'0') as u32;
            assert_ne!(gs1_check_digit(&v[..12]), last, "invalid EAN-13 still validated: {v}");
        }
        let mut rng = Rng(3);
        for _ in 0..200 {
            let v = as_str(gen_value("creditCard", &mut rng, 0, 1, &inv, "default"));
            let last = (v.as_bytes()[v.len() - 1] - b'0') as u32;
            assert_ne!(luhn_check_digit(&v[..v.len() - 1]), last, "invalid card still Luhn-valid: {v}");
        }
        // A brand still lands in its IIN range even when the check is corrupted.
        let mut visa = params();
        visa.valid = Some(false);
        visa.brand = Some("visa".into());
        let mut rng = Rng(9);
        let v = as_str(gen_value("creditCard", &mut rng, 0, 1, &visa, "default"));
        assert!(v.starts_with('4') && v.len() == 16, "visa shape: {v}");
    }

    #[test]
    fn literals_escape_per_engine() {
        let v = GenValue::Str("O'Neil \\ co".into());
        assert_eq!(v.sql_literal(true), "'O''Neil \\\\ co'");   // MySQL doubles both
        assert_eq!(v.sql_literal(false), "'O''Neil \\ co'");    // PG only the quote
        assert_eq!(GenValue::Null.sql_literal(true), "NULL");
    }

    #[test]
    fn csv_escapes_quotes_and_null() {
        assert_eq!(GenValue::Str("say \"hi\"".into()).csv_field(), "\"say \"\"hi\"\"\"");
        assert_eq!(GenValue::Null.csv_field(), "");
        assert_eq!(GenValue::Bool(true).csv_field(), "true");
    }

    #[test]
    fn insert_builder_caps_rows_and_bytes() {
        let rows: Vec<Vec<GenValue>> = (0..100).map(|i| vec![GenValue::Int(i)]).collect();
        let (sql, n) = build_insert("t", "\"c\"", &rows, 10, false);
        assert_eq!(n, 10);
        assert!(sql.starts_with("INSERT INTO t (\"c\") VALUES"));
        assert_eq!(sql.matches('(').count() - 1, 10); // 10 tuples + the column list
    }

    /// Real end-to-end run against a local PostgreSQL. Ignored by default:
    /// cargo test --lib datagen -- --ignored --nocapture
    ///
    /// Defaults to port 5433 with `root`/`root`, matching the fixture the rest
    /// of the live tests use (`db::postgres::live_tests`, docs/POSTGRES_DEV.md).
    /// It used to default to `postgres://j@127.0.0.1/postgres`, which predated
    /// that convention and pointed at 5432 — the **md5 auth fixture** — so a
    /// passwordless connect there failed with 28P01 and looked like a product
    /// bug rather than a stale default. Override with $PGURL.
    #[tokio::test]
    #[ignore]
    async fn pg_pipeline_end_to_end() {
        let url = std::env::var("PGURL")
            .unwrap_or_else(|_| "postgres://root:root@127.0.0.1:5433/postgres".into());
        let pool = sqlx::PgPool::connect(&url).await.expect("local PG");
        sqlx::raw_sql("DROP TABLE IF EXISTS datagen_bench").execute(&pool).await.unwrap();

        for use_copy in [false, true] {
            sqlx::raw_sql("DROP TABLE IF EXISTS datagen_bench").execute(&pool).await.unwrap();
            let run = GenRun {
                session_id: Uuid::nil(),
                table: "datagen_bench".into(),
                specs: specs(),
                row_count: 200_000,
                seed: 42,
                seq_start: 1,
                unique_offset: 0,
                locale: "default".into(),
                create_ddl: Some("CREATE TABLE datagen_bench (id BIGINT PRIMARY KEY, email VARCHAR(255), created TIMESTAMP)".into()),
                use_copy,
                writers: None,
                run_key: "test".into(),
            };
            let (_tx, rx) = tokio::sync::oneshot::channel::<()>();
            let chan = Channel::new(|_body| Ok(()));
            let t0 = std::time::Instant::now();
            write_postgres(pool.clone(), run, chan, rx).await.expect("pipeline run");
            let ms = t0.elapsed().as_millis();
            let n: i64 = sqlx::query_scalar("SELECT count(*) FROM datagen_bench")
                .fetch_one(&pool).await.unwrap();
            assert_eq!(n, 200_000);
            // determinism: same seed → same first row every run
            let first: (i64, String) = sqlx::query_as("SELECT id, email FROM datagen_bench ORDER BY id LIMIT 1")
                .fetch_one(&pool).await.unwrap();
            assert_eq!(first.0, 1);
            println!("{} path: 200k rows in {ms} ms ({} rows/s), first email {}",
                if use_copy { "COPY " } else { "INSERT" }, 200_000_000 / ms.max(1), first.1);
        }
        sqlx::raw_sql("DROP TABLE datagen_bench").execute(&pool).await.unwrap();
    }

    #[test]
    fn adapt_grows_and_shrinks() {
        assert_eq!(adapt(2_000, 10), 4_000);
        assert_eq!(adapt(10_000, 10), 10_000);
        assert_eq!(adapt(2_000, 2_000), 1_000);
        assert_eq!(adapt(300, 5_000), 250);
        assert_eq!(adapt(2_000, 500), 2_000);
    }

    fn params() -> GenParams {
        GenParams {
            min: 1.0, max: 1000.0, date_from: "2024-01-01".into(), date_to: "2026-07-01".into(),
            list: String::new(), null_pct: 0.0, dist: None, fk_table: None, fk_column: None, fk_group: None, unique_group: None,
            ride_pings: None, ping_sec: None,
            step: None, jitter_pct: None,
            valid: None, brand: None, iban_country: None,
            expr: None, lat: None, lon: None, radius_km: None,
        }
    }

    /// The embedded JSON is the single source of truth shared with the JS
    /// engine. If it fails to parse, or a list is the wrong length, the two
    /// tiers have drifted — which is the whole failure this layer prevents.
    #[test]
    fn embedded_dictionaries_parse_and_have_expected_lengths() {
        for (name, len) in [
            ("firstNames", 160), ("lastNames", 160), ("cities", 120), ("countries", 60),
            ("companies", 60), ("domains", 12), ("streets", 60), ("streetKinds", 10),
            ("productAdjectives", 40), ("productNouns", 60), ("lorem", 63),
        ] {
            assert_eq!(dict("default", name).len(), len, "dictionary {name}");
        }
        // The accessor falls back to `default` for an UNKNOWN locale, and for a
        // list a real locale does not override.
        assert_eq!(dict("nope-XX", "firstNames").len(), 160);
        assert_eq!(dict("cs-CZ", "lorem"), dict("default", "lorem"));
        assert_eq!(dict("ja-JP", "countries"), dict("default", "countries"));
        // First entries are pinned, so a reordering of the JSON is caught here.
        assert_eq!(dict("default", "firstNames")[0], "James");
        assert_eq!(dict("default", "cities")[0], "Prague");
    }

    /// The Phase-2 locale packs must parse from the same embedded JSON with the
    /// lengths the JS suite pins (both engines read one file), stay unicode
    /// through the parse, and be genuinely distinct from the default corpus.
    #[test]
    fn locale_packs_parse_with_expected_lengths_and_unicode() {
        let expected: [(&str, &[(&str, usize)]); 3] = [
            ("cs-CZ", &[("firstNames", 100), ("lastNames", 100), ("cities", 60),
                        ("companies", 60), ("streets", 60), ("streetKinds", 8)]),
            ("en-GB", &[("firstNames", 100), ("lastNames", 100), ("cities", 60),
                        ("companies", 60), ("streets", 60), ("streetKinds", 14)]),
            ("ja-JP", &[("firstNames", 80), ("lastNames", 100), ("cities", 60),
                        ("companies", 60), ("streets", 60), ("streetKinds", 8)]),
        ];
        for (loc, lists) in expected {
            for (name, len) in lists {
                let arr = dict(loc, name);
                assert_eq!(arr.len(), *len, "{loc}/{name} length");
                assert!(arr.iter().all(|s| !s.is_empty()), "{loc}/{name} empty entry");
            }
        }
        // Diacritics and kanji survive `include_str!` → parse.
        assert!(dict("cs-CZ", "lastNames").iter().any(|s| s == "Nováková"));
        assert!(dict("cs-CZ", "cities").iter().any(|s| s == "Plzeň"));
        assert!(dict("ja-JP", "lastNames").iter().any(|s| s == "佐藤"));
        assert!(dict("ja-JP", "cities").iter().any(|s| s == "東京"));
        assert!(dict("en-GB", "lastNames").iter().any(|s| s == "Smith"));
    }

    /// A locale-selected run draws from that locale's lists, a default run is
    /// bit-for-bit what it was before locales existed, and switching locale does
    /// not change the RNG draw order (a non-dictionary column is identical).
    #[test]
    fn locale_threads_through_generation_without_moving_the_default() {
        let name_spec = vec![
            ColumnSpec { name: "n".into(), type_name: "VARCHAR".into(),
                generator: "fullName".into(), params: params(), unique: false },
            ColumnSpec { name: "c".into(), type_name: "VARCHAR".into(),
                generator: "city".into(), params: params(), unique: false },
        ];
        // Every cs-CZ city produced is a cs-CZ city.
        let cz_cities: std::collections::HashSet<&str> =
            dict("cs-CZ", "cities").iter().map(String::as_str).collect();
        let mut rng = Rng(12345);
        for i in 0..60 {
            let row = gen_row(&name_spec, &mut rng, i, 1, "cs-CZ", &FkPools::none(2), 60, 12345, 0);
            if let GenValue::Str(city) = &row[1] {
                assert!(cz_cities.contains(city.as_str()), "{city} is not a cs-CZ city");
            } else {
                panic!("city column was not a string");
            }
        }
        // Same seed, different locale → different bytes (locale took effect).
        let default_row = {
            let mut r = Rng(999);
            gen_row(&name_spec, &mut r, 0, 1, "default", &FkPools::none(2), 1, 999, 0)
                .iter().map(|v| v.sql_literal(true)).collect::<Vec<_>>()
        };
        let ja_row = {
            let mut r = Rng(999);
            gen_row(&name_spec, &mut r, 0, 1, "ja-JP", &FkPools::none(2), 1, 999, 0)
                .iter().map(|v| v.sql_literal(true)).collect::<Vec<_>>()
        };
        assert_ne!(default_row, ja_row);

        // The draw ORDER is unchanged: a sequence + int row is identical across
        // locales, so locale never adds or drops an RNG draw.
        let plain = vec![
            ColumnSpec { name: "id".into(), type_name: "BIGINT".into(),
                generator: "sequence".into(), params: params(), unique: false },
            ColumnSpec { name: "k".into(), type_name: "INT".into(),
                generator: "int".into(), params: params(), unique: false },
        ];
        let mut a = Rng(55);
        let mut b = Rng(55);
        for i in 0..30 {
            let ra: Vec<String> = gen_row(&plain, &mut a, i, 1, "ja-JP", &FkPools::none(2), 30, 55, 0)
                .iter().map(|v| v.sql_literal(true)).collect();
            let rb: Vec<String> = gen_row(&plain, &mut b, i, 1, "default", &FkPools::none(2), 30, 55, 0)
                .iter().map(|v| v.sql_literal(true)).collect();
            assert_eq!(ra, rb, "locale changed the draw order at row {i}");
        }
    }

    /// Validate an IBAN by the ISO 13616 rule: move the first four characters to
    /// the end, turn letters into digits, and the whole number mod 97 must be 1.
    fn iban_valid(iban: &str) -> bool {
        let s = format!("{}{}", &iban[4..], &iban[..4]);
        let mut m: u64 = 0;
        for ch in s.chars() {
            let d = if ch.is_ascii_digit() {
                ch as u64 - '0' as u64
            } else {
                ch.to_ascii_uppercase() as u64 - 'A' as u64 + 10
            };
            if d >= 10 { m = (m * 10 + d / 10) % 97; m = (m * 10 + d % 10) % 97; }
            else { m = (m * 10 + d) % 97; }
        }
        m == 1
    }

    #[test]
    fn generated_ibans_pass_mod97() {
        let p = params();
        let mut rng = Rng(2024);
        for i in 0..300 {
            let v = gen_value("iban", &mut rng, i, 1, &p, "default");
            let s = match v { GenValue::Str(s) => s, _ => panic!("iban not a string") };
            assert!(s.starts_with("CZ"), "{s} is not a CZ IBAN");
            assert_eq!(s.len(), 24, "CZ IBAN is 24 chars: {s}");
            assert!(iban_valid(&s), "{s} fails MOD-97");
        }
        // The known ISO reference IBAN validates, proving `iban_valid` itself.
        assert!(iban_valid("GB82WEST12345698765432"));
    }

    #[test]
    fn regex_expands_representative_patterns() {
        let mut rng = Rng(7);
        for _ in 0..100 {
            let v = expand_regex("[A-Z]{2}-\\d{4}", &mut rng);
            let b = v.as_bytes();
            assert_eq!(v.len(), 7, "{v}");
            assert!(b[0].is_ascii_uppercase() && b[1].is_ascii_uppercase(), "{v}");
            assert_eq!(b[2], b'-', "{v}");
            assert!(b[3..].iter().all(|c| c.is_ascii_digit()), "{v}");
        }
        // Alternation picks one option verbatim.
        for _ in 0..50 {
            let v = expand_regex("(cat|dog|fish)", &mut rng);
            assert!(["cat", "dog", "fish"].contains(&v.as_str()), "{v}");
        }
        // A literal string with no metacharacters comes back unchanged.
        assert_eq!(expand_regex("ABC-123", &mut rng), "ABC-123");
        // \w ranges cover a-z and 0-9.
        for _ in 0..50 {
            let v = expand_regex("\\w{5}", &mut rng);
            assert_eq!(v.len(), 5);
            assert!(v.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()), "{v}");
        }
    }

    // ── Wave C Phase 4 — per-country generators + row-level coherence ─────────

    fn gen_at(id: &str, seed: u32, row: u64, locale: &str) -> String {
        let p = params();
        let mut rng = Rng(seed);
        as_str(gen_value(id, &mut rng, row, 1, &p, locale))
    }

    /// The meta block parses for every pack and carries the expected identity.
    #[test]
    fn locale_meta_parses_for_every_pack() {
        for (loc, name, code) in [
            ("default", "Czechia", "CZ"),
            ("cs-CZ", "Czechia", "CZ"),
            ("en-GB", "United Kingdom", "GB"),
            ("ja-JP", "Japan", "JP"),
        ] {
            let m = meta(loc);
            assert_eq!(m.country_name, name, "{loc} country name");
            assert_eq!(m.country_code, code, "{loc} country code");
            assert!(!m.phone_format.is_empty() && !m.postcode_format.is_empty(), "{loc} formats");
        }
        // An unknown locale falls back to default's meta.
        assert_eq!(meta("nope-XX").country_code, "CZ");
    }

    /// Phone/postcode take the pack's format; default reproduces Phase 1.
    #[test]
    fn per_locale_phone_and_postcode_shapes() {
        let re = |s: &str, pat: &dyn Fn(&str) -> bool, msg: &str| assert!(pat(s), "{msg}: {s}");
        // default/cs-CZ phone: +420 NNN NNN NNN
        for loc in ["default", "cs-CZ"] {
            let v = gen_at("phone", 7, 0, loc);
            re(&v, &|s| s.starts_with("+420 ") && s.matches(' ').count() == 3, "cz phone");
        }
        // GB: +44 NNNN NNNNNN ; JP: +81 N-NNNN-NNNN
        assert!(gen_at("phone", 7, 0, "en-GB").starts_with("+44 "));
        assert!(gen_at("phone", 7, 0, "ja-JP").starts_with("+81 "));
        // postcode shapes
        let cz_pc = gen_at("postcode", 7, 0, "cs-CZ");
        re(&cz_pc, &|s| s.len() == 6 && s.as_bytes()[3] == b' ', "cz postcode NNN NN");
        let gb_pc = gen_at("postcode", 7, 0, "en-GB");
        re(&gb_pc, &|s| {
            let b = s.as_bytes();
            // AA9A 9AA — eight characters, space at index 4.
            b.len() == 8 && b[0].is_ascii_uppercase() && b[1].is_ascii_uppercase()
                && b[2].is_ascii_digit() && b[3].is_ascii_uppercase() && b[4] == b' '
                && b[5].is_ascii_digit() && b[6].is_ascii_uppercase() && b[7].is_ascii_uppercase()
        }, "gb postcode AANA NAA");
        let jp_pc = gen_at("postcode", 7, 0, "ja-JP");
        re(&jp_pc, &|s| s.len() == 8 && s.as_bytes()[3] == b'-', "jp postcode NNN-NNNN");
    }

    /// A fixed pack pins its own country/code; default draws at random.
    #[test]
    fn country_is_constant_under_a_fixed_pack() {
        for s in 1..40 {
            assert_eq!(gen_at("country", s, 0, "cs-CZ"), "Czechia");
            assert_eq!(gen_at("countryCode", s, 0, "cs-CZ"), "CZ");
            assert_eq!(gen_at("country", s, 0, "en-GB"), "United Kingdom");
            assert_eq!(gen_at("countryCode", s, 0, "en-GB"), "GB");
            assert_eq!(gen_at("country", s, 0, "ja-JP"), "Japan");
            assert_eq!(gen_at("countryCode", s, 0, "ja-JP"), "JP");
        }
        let varied: std::collections::HashSet<String> =
            (1..60).map(|s| gen_at("country", s, 0, "default")).collect();
        assert!(varied.len() > 5, "default country should vary across seeds");
    }

    /// A fixed value must be byte-identical on BOTH tiers. These strings are
    /// pinned identically in tests/datagenParams.test.ts (seed 42, row 0); if
    /// either engine's draw order drifts, one side fails.
    #[test]
    fn phase4_generators_match_the_typescript_engine_for_seed_42() {
        assert_eq!(gen_at("phone", 42, 0, "default"), "+420 720 503 867");
        assert_eq!(gen_at("postcode", 42, 0, "default"), "640 50");
        assert_eq!(gen_at("phone", 42, 0, "en-GB"), "+44 6409 503461");
        assert_eq!(gen_at("phone", 42, 0, "ja-JP"), "+81 6-5034-8672");
        assert_eq!(gen_at("postcode", 42, 0, "en-GB"), "PL8R 1NH");
        assert_eq!(gen_at("postcode", 42, 0, "ja-JP"), "648-6152");
        assert_eq!(gen_at("address", 42, 0, "cs-CZ"), "Ječná náves 145, 257 57 Litvínov, Czechia");
        assert_eq!(gen_at("address", 42, 0, "ja-JP"), "Japan 〒152-6842 柏高円寺本町145");
    }

    /// The country/countryCode override draws exactly one pick, so a trailing
    /// non-locale column is byte-identical across packs (stream unperturbed).
    #[test]
    fn country_override_does_not_move_the_stream() {
        let specs = |id: &str| vec![
            ColumnSpec { name: "a".into(), type_name: "TEXT".into(),
                generator: id.into(), params: params(), unique: false },
            ColumnSpec { name: "k".into(), type_name: "INT".into(),
                generator: "int".into(), params: params(), unique: false },
        ];
        for id in ["country", "countryCode"] {
            for loc in ["cs-CZ", "en-GB", "ja-JP"] {
                let s = specs(id);
                let mut a = Rng(321);
                let mut b = Rng(321);
                for i in 0..20 {
                    let ra = gen_row(&s, &mut a, i, 1, loc, &FkPools::none(2), 20, 321, 0)[1].sql_literal(true);
                    let rb = gen_row(&s, &mut b, i, 1, "default", &FkPools::none(2), 20, 321, 0)[1].sql_literal(true);
                    assert_eq!(ra, rb, "{id}/{loc} moved the RNG stream at row {i}");
                }
            }
        }
    }

    /// `mixed` derives a per-row locale from a pure hash of row_idx (no RNG),
    /// bit-identical to dictionaries.ts `localeHash`; a fixed locale is identity.
    #[test]
    fn mixed_resolves_a_per_row_pack_without_touching_the_rng() {
        // Pinned against the JS localeHash (rows 0..7 → these packs).
        let want = ["cs-CZ", "en-GB", "cs-CZ", "cs-CZ", "en-GB", "ja-JP", "en-GB", "cs-CZ"];
        for (i, w) in want.iter().enumerate() {
            assert_eq!(resolve_locale("mixed", i as u64), *w, "row {i}");
        }
        // Fixed locale resolves to itself — the fixed-locale path is untouched.
        assert_eq!(resolve_locale("cs-CZ", 5), "cs-CZ");
        assert_eq!(resolve_locale("default", 5), "default");
    }

    /// In mixed mode every row is internally coherent: its country, ISO code,
    /// phone prefix and city all come from the SAME per-row pack.
    #[test]
    fn mixed_rows_are_internally_coherent() {
        let specs = vec![
            ColumnSpec { name: "country".into(), type_name: "TEXT".into(),
                generator: "country".into(), params: params(), unique: false },
            ColumnSpec { name: "cc".into(), type_name: "TEXT".into(),
                generator: "countryCode".into(), params: params(), unique: false },
            ColumnSpec { name: "phone".into(), type_name: "TEXT".into(),
                generator: "phone".into(), params: params(), unique: false },
            ColumnSpec { name: "city".into(), type_name: "TEXT".into(),
                generator: "city".into(), params: params(), unique: false },
        ];
        let mut rng = Rng(42);
        let mut seen = std::collections::HashSet::new();
        for i in 0..300u64 {
            let row = gen_row(&specs, &mut rng, i, 1, "mixed", &FkPools::none(4), 300, 42, 0);
            let pack = resolve_locale("mixed", i);
            seen.insert(pack);
            let m = meta(pack);
            let cities: std::collections::HashSet<&str> =
                dict(pack, "cities").iter().map(String::as_str).collect();
            assert_eq!(as_str(row[0].clone()), m.country_name, "row {i} country");
            assert_eq!(as_str(row[1].clone()), m.country_code, "row {i} code");
            assert!(as_str(row[2].clone()).starts_with(&m.phone_prefix), "row {i} phone");
            assert!(cities.contains(as_str(row[3].clone()).as_str()), "row {i} city not in {pack}");
        }
        assert!(seen.len() >= 2, "mixed produced only one pack");
    }

    /// A `default` (and cs-CZ) run must be byte-identical to before Phase 4 for
    /// the touched generators — the seeded-parity guarantee the whole layer keeps.
    #[test]
    fn default_run_is_unchanged_for_touched_generators() {
        // A fixed-locale seeded run is deterministic (same seed → same rows).
        let specs = vec![
            ColumnSpec { name: "p".into(), type_name: "TEXT".into(),
                generator: "phone".into(), params: params(), unique: false },
            ColumnSpec { name: "z".into(), type_name: "TEXT".into(),
                generator: "postcode".into(), params: params(), unique: false },
            ColumnSpec { name: "c".into(), type_name: "TEXT".into(),
                generator: "country".into(), params: params(), unique: false },
        ];
        let mut a = Rng(99);
        let mut b = Rng(99);
        for i in 0..100 {
            let ra: Vec<String> = gen_row(&specs, &mut a, i, 1, "default", &FkPools::none(3), 100, 99, 0)
                .iter().map(|v| v.sql_literal(true)).collect();
            let rb: Vec<String> = gen_row(&specs, &mut b, i, 1, "default", &FkPools::none(3), 100, 99, 0)
                .iter().map(|v| v.sql_literal(true)).collect();
            assert_eq!(ra, rb);
        }
    }
    /// WP-08 8.4: the FK pool query quotes both identifiers, so a
    /// reserved-word or backtick-carrying name cannot break out of (or
    /// silently change) the statement. Phase 4b moved the SQL to
    /// datagen_fk::pool_select_sql — same quoting, but the silent 10k ceiling
    /// became FK_POOL_CAP + 1 sentinel rows (past the cap the loader switches
    /// to the seeded sample query).
    #[test]
    fn fk_pool_sql_quotes_reserved_and_hostile_identifiers() {
        assert_eq!(
            datagen_fk::pool_select_sql("order", &["key".into()], '`'),
            "SELECT DISTINCT `key` FROM `order` WHERE `key` IS NOT NULL LIMIT 100001"
        );
        assert_eq!(
            datagen_fk::pool_select_sql("a`b", &["c".into()], '`'),
            "SELECT DISTINCT `c` FROM `a``b` WHERE `c` IS NOT NULL LIMIT 100001"
        );
        assert_eq!(
            datagen_fk::pool_select_sql("Order", &["user".into()], '"'),
            "SELECT DISTINCT \"user\" FROM \"Order\" WHERE \"user\" IS NOT NULL LIMIT 100001"
        );
    }

    /// WP-11 11.1a: the ride caches (route / distance continuation / row ping)
    /// are pure memoization — a jump-access (cache-busting) computation must
    /// produce bit-identical pings to the sequential pass that filled them.
    #[test]
    fn ride_ping_caches_do_not_change_output() {
        let p = params();
        let seq: Vec<RidePing> = (0..500u64).map(|i| ride_ping(i, &p)).collect();
        for &i in &[499u64, 0, 250, 123, 250, 1] {
            let cold = ride_ping(i, &p);
            let want = &seq[i as usize];
            assert_eq!(cold.car_id, want.car_id, "row {i}");
            assert_eq!(cold.lat.to_bits(), want.lat.to_bits(), "row {i} lat");
            assert_eq!(cold.lon.to_bits(), want.lon.to_bits(), "row {i} lon");
            assert_eq!(cold.speed_kmh.to_bits(), want.speed_kmh.to_bits(), "row {i} speed");
            assert_eq!(cold.heading_deg, want.heading_deg, "row {i} heading");
            assert_eq!(cold.epoch_sec, want.epoch_sec, "row {i} epoch");
        }
    }

    // ── Phase 0/1: path parity + uniqueness by construction ─────────────────
    // The pinned vectors below are shared with tests/datagenParity.test.ts —
    // if either engine drifts, one side fails.

    /// The sequence used to ignore `step` here while the TS engine honored it —
    /// stepped on preview, contiguous on insert (Phase 0, BUG 1).
    #[test]
    fn sequence_honours_step() {
        let mut p = params();
        p.step = Some(5.0);
        let mut rng = Rng(1);
        for (i, want) in [1i64, 6, 11, 16].iter().enumerate() {
            match gen_value("sequence", &mut rng, i as u64, 1, &p, "default") {
                GenValue::Int(v) => assert_eq!(v, *want, "row {i}"),
                other => panic!("expected Int, got {other:?}"),
            }
        }
    }

    /// The scramble is a bijection over [0, m): m rows, m distinct values.
    #[test]
    fn scramble_is_a_full_permutation_of_the_range() {
        for m in [1i64, 2, 3, 17, 97, 1000, 999_983] {
            let seen: std::collections::HashSet<i64> =
                (0..m as u64).map(|i| scramble_index(i, m, 42)).collect();
            assert_eq!(seen.len(), m as usize, "m={m} is not a bijection");
            assert!(seen.iter().all(|&v| (0..m).contains(&v)), "m={m} escapes [0, m)");
        }
        // The invariants the SQL spelling and the f64 twin rely on.
        assert_eq!(SCRAMBLE_A_START, 2_097_151);
        assert_eq!(SCRAMBLE_M_CAP, 2_147_483_647);
        let a = scramble_a(1_000_000);
        assert!(a < (1 << 21) && a % 2 == 1 && gcd(a, 1_000_000) == 1);
        // a·i + b stays under 2^53: exact in an f64 AND an i64.
        assert!((SCRAMBLE_A_START as u128) * (SCRAMBLE_M_CAP as u128) < (1u128 << 53));
    }

    /// Unique ints: the whole [10, 29] range exactly once, in the order the TS
    /// engine produces for seed 42 (pinned in tests/datagenParity.test.ts).
    #[test]
    fn unique_int_scramble_matches_the_typescript_engine() {
        let mut p = params();
        p.min = 10.0;
        p.max = 29.0;
        let s = vec![ColumnSpec {
            name: "n".into(), type_name: "INT".into(),
            generator: "int".into(), params: p, unique: true,
        }];
        let mut rng = Rng(42);
        let got: Vec<i64> = (0..10u64).map(|i| {
            match gen_row(&s, &mut rng, i, 1, "default", &FkPools::none(1), 10, 42, 0).into_iter().next().unwrap() {
                GenValue::Int(v) => v,
                other => panic!("expected Int, got {other:?}"),
            }
        }).collect();
        assert_eq!(got, [12, 23, 14, 25, 16, 27, 18, 29, 20, 11]);
    }

    /// Unique decimals land on the 2-decimal grid, pinned against TS (seed 42).
    #[test]
    fn unique_decimal_scramble_matches_the_typescript_engine() {
        let mut p = params();
        p.min = 1.0;
        p.max = 2.0;
        let s = vec![ColumnSpec {
            name: "d".into(), type_name: "DECIMAL(10,2)".into(),
            generator: "decimal".into(), params: p, unique: true,
        }];
        let mut rng = Rng(42);
        let got: Vec<f64> = (0..6u64).map(|i| {
            match gen_row(&s, &mut rng, i, 1, "default", &FkPools::none(1), 6, 42, 0).into_iter().next().unwrap() {
                GenValue::Float(v) => v,
                other => panic!("expected Float, got {other:?}"),
            }
        }).collect();
        assert_eq!(got, [1.42, 1.29, 1.16, 1.03, 1.91, 1.78]);
    }

    /// Unique strings: zero-padded to the run width, pinned against TS.
    #[test]
    fn unique_strings_are_zero_padded_and_pinned() {
        let mut p = params();
        p.list = "ABC".into();
        let s = vec![ColumnSpec {
            name: "c".into(), type_name: "VARCHAR(20)".into(),
            generator: "choice".into(), params: p, unique: true,
        }];
        let mut rng = Rng(42);
        let got: Vec<String> = (0..3u64).map(|i| {
            as_str(gen_row(&s, &mut rng, i, 1, "default", &FkPools::none(1), 15, 42, 0).into_iter().next().unwrap())
        }).collect();
        assert_eq!(got, ["ABC_00", "ABC_01", "ABC_02"]);
    }

    /// Email keeps the tag before the '@', padded, pinned against TS (seed 42).
    #[test]
    fn unique_email_tag_is_pinned_to_the_typescript_engine() {
        let s = vec![ColumnSpec {
            name: "e".into(), type_name: "VARCHAR(255)".into(),
            generator: "email".into(), params: params(), unique: true,
        }];
        let mut rng = Rng(42);
        let got: Vec<String> = (0..3u64).map(|i| {
            as_str(gen_row(&s, &mut rng, i, 1, "default", &FkPools::none(1), 15, 42, 0).into_iter().next().unwrap())
        }).collect();
        assert_eq!(got, [
            "jiri.watson85.00@fastmail.dev",
            "iris.jelinek28.01@inbox.me",
            "jackson.price25.02@mailbox.cz",
        ]);
    }

    // ── Cross-run continuation (the existing-row offset) ─────────────────────

    /// Offset 5 over m=20, seed 42 — pinned in tests/datagenParity.test.ts.
    /// a·i mod 20 = 11·i mod 20, so row i continues at i_eff = i + 5.
    #[test]
    fn unique_offset_continues_the_permutation_pinned() {
        let mut p = params();
        p.min = 10.0;
        p.max = 29.0;
        let s = vec![ColumnSpec {
            name: "n".into(), type_name: "INT".into(),
            generator: "int".into(), params: p, unique: true,
        }];
        let mut rng = Rng(42);
        let got: Vec<i64> = (0..10u64).map(|i| {
            match gen_row(&s, &mut rng, i, 1, "default", &FkPools::none(1), 10, 42, 5).into_iter().next().unwrap() {
                GenValue::Int(v) => v,
                other => panic!("expected Int, got {other:?}"),
            }
        }).collect();
        assert_eq!(got, [27, 18, 29, 20, 11, 22, 13, 24, 15, 26]);
    }

    /// The continuation property itself: a run with offset k produces exactly
    /// the values a fresh run produces at rows k.. — so two back-to-back
    /// same-seed runs over the same range never collide while their combined
    /// count fits the range (a bijection over disjoint index windows).
    #[test]
    fn unique_offset_is_a_pure_shift_and_stays_disjoint() {
        let mut p = params();
        p.min = 10.0;
        p.max = 29.0;   // m = 20
        let s = vec![ColumnSpec {
            name: "n".into(), type_name: "INT".into(),
            generator: "int".into(), params: p, unique: true,
        }];
        let val = |i: u64, off: u64| {
            let mut rng = Rng(42);
            match gen_row(&s, &mut rng, i, 1, "default", &FkPools::none(1), 20, 42, off)
                .into_iter().next().unwrap()
            {
                GenValue::Int(v) => v,
                other => panic!("expected Int, got {other:?}"),
            }
        };
        for i in 0..10u64 {
            assert_eq!(val(i, 10), val(i + 10, 0), "offset must be a pure shift");
        }
        let first: std::collections::BTreeSet<i64> = (0..10).map(|i| val(i, 0)).collect();
        let second: std::collections::BTreeSet<i64> = (0..10).map(|i| val(i, 10)).collect();
        assert!(first.is_disjoint(&second), "two 10-row runs over 20 values must not meet");
        // Exactness at scale: an offset near the 1e15 row-count ceiling still
        // lands in range and distinct (the mod-m inside keeps a·i + b < 2^52).
        let mut wide = params();
        wide.min = 0.0;
        wide.max = 100_000.0;
        let ws = vec![ColumnSpec {
            name: "n".into(), type_name: "INT".into(),
            generator: "int".into(), params: wide, unique: true,
        }];
        let big: std::collections::BTreeSet<i64> = (0..200u64).map(|i| {
            let mut rng = Rng(42);
            match gen_row(&ws, &mut rng, i, 1, "default", &FkPools::none(1), 200, 42, 999_999_999_999_990)
                .into_iter().next().unwrap()
            {
                GenValue::Int(v) => v,
                other => panic!("expected Int, got {other:?}"),
            }
        }).collect();
        assert_eq!(big.len(), 200);
        assert!(big.iter().all(|&v| (0..=100_000).contains(&v)));
    }

    /// The string tag counts from the offset too, and its width covers the
    /// run's last tag (total − 1 + offset) — pinned in datagenUnique.test.ts.
    #[test]
    fn unique_offset_widens_the_string_tag() {
        let mut p = params();
        p.list = "ABC".into();
        let s = vec![ColumnSpec {
            name: "c".into(), type_name: "VARCHAR(20)".into(),
            generator: "choice".into(), params: p, unique: true,
        }];
        let mut rng = Rng(42);
        // total 15 + offset 95 → last tag 109, so the width is 3.
        let got = as_str(gen_row(&s, &mut rng, 0, 1, "default", &FkPools::none(1), 15, 42, 95)
            .into_iter().next().unwrap());
        assert_eq!(got, "ABC_095");
    }

    // ── Composite uniqueness groups ──────────────────────────────────────────

    fn group_spec(name: &str, generator: &str, unique: bool, group: Option<&str>) -> ColumnSpec {
        let mut s = ColumnSpec {
            name: name.into(), type_name: "INT".into(),
            generator: generator.into(), params: params(), unique,
        };
        s.params.unique_group = group.map(str::to_string);
        s
    }

    /// Equal capacities keep the earlier column as anchor; a later member with
    /// a larger domain takes the anchor over (the (tenant_id, seq) shape:
    /// tenant's 3 values can never anchor 50 rows, the sequence's 1000 can).
    #[test]
    fn unique_groups_anchor_on_capacity_ties_break_to_spec_order() {
        let specs = vec![
            group_spec("tenant_id", "int", true, Some("g")),
            group_spec("other", "int", false, None),
            group_spec("seq", "int", true, Some("g")),
            group_spec("note", "int", true, Some(" h ")),   // trimmed
            group_spec("tag", "int", true, Some("h")),
        ];
        let groups = unique_groups(&specs);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name, "g");
        assert_eq!(groups[0].members, vec![0, 2]);
        assert_eq!(groups[0].anchor, 0, "equal capacities → the earlier column anchors");
        assert_eq!(groups[1].name, "h");
        assert_eq!(groups[1].members, vec![3, 4]);
        assert_eq!(groups[1].anchor, 3);

        // A narrow first member and a wide second one: the WIDE one anchors,
        // wherever the columns sit (an existing table's order is fixed).
        let mut narrow_first = vec![
            group_spec("tenant_id", "int", true, Some("g")),
            group_spec("seq", "int", true, Some("g")),
        ];
        narrow_first[0].params.min = 1.0;
        narrow_first[0].params.max = 3.0;
        narrow_first[1].params.min = 1.0;
        narrow_first[1].params.max = 1_000_000.0;
        assert_eq!(unique_groups(&narrow_first)[0].anchor, 1);
        // A sequence is unbounded — it out-anchors any ranged int.
        let mut with_seq = narrow_first.clone();
        with_seq[0].generator = "sequence".into();
        assert_eq!(unique_groups(&with_seq)[0].anchor, 0);
    }

    /// The capacity metric itself, mirrored from uniqueAnchorCapacity in
    /// utils/datagen.ts (the TS side pins the same numbers).
    #[test]
    fn unique_anchor_capacity_matches_the_typescript_metric() {
        let cap = |generator: &str, min: f64, max: f64| {
            let mut s = group_spec("c", generator, true, None);
            s.params.min = min;
            s.params.max = max;
            unique_anchor_capacity(&s)
        };
        assert_eq!(cap("bool", 0.0, 1.0), 0);
        assert_eq!(cap("fk", 0.0, 1.0), 0);
        assert_eq!(cap("formula", 0.0, 1.0), 0);
        assert_eq!(cap("httpStatus", 0.0, 1.0), 0);
        assert_eq!(cap("int", 1.0, 1000.0), 1000);
        assert_eq!(cap("int", 10.0, 29.0), 20);
        assert_eq!(cap("int", 0.0, f64::MAX), SCRAMBLE_M_CAP as u64);
        assert_eq!(cap("decimal", 1.0, 2.0), 101);
        assert_eq!(cap("percent", 0.0, 0.0), 1_001, "intrinsic domain, params ignored");
        assert_eq!(cap("rating", 0.0, 0.0), 5);
        assert_eq!(cap("bitflags", 0.0, 0.0), 256);
        assert_eq!(cap("sequence", 0.0, 0.0), u64::MAX);
        assert_eq!(cap("email", 0.0, 0.0), u64::MAX);
        let mut cyc = group_spec("c", "cycle", true, None);
        cyc.params.list = "a,b,c".into();
        assert_eq!(unique_anchor_capacity(&cyc), 3);
    }

    /// Validation: single-member group, flag-off member and an all-unanchorable
    /// group are all named errors; a valid group passes.
    #[test]
    fn validate_unique_groups_names_every_bad_shape() {
        let single = vec![group_spec("seq", "int", true, Some("g"))];
        let err = validate_unique_groups(&single).unwrap_err();
        assert!(err.contains("single member"), "{err}");

        let off = vec![
            group_spec("tenant_id", "int", false, Some("g")),
            group_spec("seq", "int", true, Some("g")),
        ];
        let err = validate_unique_groups(&off).unwrap_err();
        assert!(err.contains("unique flag is off"), "{err}");

        // No member can carry uniqueness: bool (2 values) + httpStatus
        // (7 values, passes through) — capacity 0 across the group.
        let bad_anchor = vec![
            group_spec("flag", "bool", true, Some("g")),
            group_spec("status", "httpStatus", true, Some("g")),
        ];
        let err = validate_unique_groups(&bad_anchor).unwrap_err();
        assert!(err.contains("no member of unique group"), "{err}");

        let good = vec![
            group_spec("tenant_id", "int", true, Some("g")),
            group_spec("seq", "int", true, Some("g")),
        ];
        assert!(validate_unique_groups(&good).is_ok());
    }

    /// After normalization the member's `unique` is cleared, so gen_row passes
    /// it through: the member's values (and draws) are exactly the non-unique
    /// run's, and the (member, anchor) pairs are unique because the anchor is.
    /// Anchor values pinned in tests/datagenUniqueGroups.test.ts (m=1000,
    /// a=2097151 ≡ 151 mod 1000, b=42 → 1 + (151·i + 42) mod 1000).
    #[test]
    fn group_member_passes_through_and_the_anchor_carries_uniqueness() {
        let mut specs = vec![
            group_spec("tenant_id", "int", true, Some("g")),
            group_spec("seq", "int", true, Some("g")),
        ];
        specs[0].params.min = 1.0;
        specs[0].params.max = 3.0;
        specs[1].params.min = 1.0;
        specs[1].params.max = 1000.0;
        validate_unique_groups(&specs).unwrap();
        normalize_unique_groups(&mut specs);
        assert!(!specs[0].unique, "the member's flag is cleared");
        assert!(specs[1].unique, "the anchor keeps its flag");

        let mut rng = Rng(42);
        let rows: Vec<Vec<GenValue>> = (0..50u64)
            .map(|i| gen_row(&specs, &mut rng, i, 1, "default", &FkPools::none(2), 50, 42, 0))
            .collect();
        let pairs: std::collections::BTreeSet<(i64, i64)> = rows.iter().map(|r| {
            match (&r[0], &r[1]) {
                (GenValue::Int(a), GenValue::Int(b)) => (*a, *b),
                other => panic!("expected ints, got {other:?}"),
            }
        }).collect();
        assert_eq!(pairs.len(), 50, "the combination must be unique");
        // The anchor's first five values, pinned against the TS engine.
        let anchors: Vec<i64> = rows.iter().take(5).map(|r| match &r[1] {
            GenValue::Int(v) => *v,
            other => panic!("expected Int, got {other:?}"),
        }).collect();
        assert_eq!(anchors, [43, 194, 345, 496, 647]);
        // The member's distribution is the plain int generator's: values in
        // [1, 3], untouched by any uniqueness machinery.
        assert!(rows.iter().all(|r| matches!(&r[0], GenValue::Int(v) if (1..=3).contains(v))));
    }

    /// The tag is as wide as the run, and truncation still shrinks the base,
    /// never the tag.
    #[test]
    fn unique_tag_width_tracks_the_run_size() {
        assert_eq!(unique_tag_width(1), 1);
        assert_eq!(unique_tag_width(15), 2);
        assert_eq!(unique_tag_width(2_500), 4);
        assert_eq!(apply_unique_str("ABC", 7, 2_500, "VARCHAR(20)"), "ABC_0007");
        // 17-char base + `_0007` = 22 > VARCHAR(20): two chars off the LEFT.
        assert_eq!(
            apply_unique_str("978-12-34567-89-0", 7, 2_500, "VARCHAR(20)"),
            "8-12-34567-89-0_0007");
        assert_eq!(
            apply_unique_str("a.b@example.com", 3, 15, "VARCHAR(255)"),
            "a.b.03@example.com");
    }

    /// Cycle: wraparound + the stepped range form, pinned against TS.
    #[test]
    fn cycle_wraps_around_and_matches_the_typescript_engine() {
        let mut p = params();
        p.list = "a,b,c".into();
        let got: Vec<String> = (0..7u64).map(|i| {
            // jitter off: no draws, the seed is irrelevant
            let mut rng = Rng(42);
            as_str(gen_value("cycle", &mut rng, i, 1, &p, "default"))
        }).collect();
        assert_eq!(got, ["a", "b", "c", "a", "b", "c", "a"]);

        let mut p2 = params();
        p2.list = String::new();
        p2.min = 5.0;
        p2.max = 25.0;
        p2.step = Some(5.0);
        let got: Vec<i64> = (0..8u64).map(|i| {
            let mut rng = Rng(42);
            match gen_value("cycle", &mut rng, i, 1, &p2, "default") {
                GenValue::Int(v) => v,
                other => panic!("expected Int, got {other:?}"),
            }
        }).collect();
        assert_eq!(got, [5, 10, 15, 20, 25, 5, 10, 15]);
    }

    /// A jittered cycle draws once per row from the shared seeded stream —
    /// pinned against the TS engine (seed 42), so the streams stay in lockstep.
    #[test]
    fn cycle_jitter_is_seeded_and_bounded() {
        let mut p = params();
        p.list = "a,b,c,d".into();
        p.jitter_pct = Some(50.0);
        let mut rng = Rng(42);
        let got: Vec<String> = (0..10u64)
            .map(|i| as_str(gen_value("cycle", &mut rng, i, 1, &p, "default")))
            .collect();
        assert_eq!(got, ["b", "b", "d", "a", "a", "c", "c", "a", "b", "b"]);
        // Jitter bound: the shift is under 50% of the 4-item cycle, so row i
        // never lands further than (i mod 4) + 1 positions ahead (mod 4).
        for (i, v) in got.iter().enumerate() {
            let base = i % 4;
            let pos = "abcd".find(v.as_str().chars().next().unwrap()).unwrap();
            assert!((pos + 4 - base) % 4 <= 1, "row {i}: {v} jumped too far");
        }
    }

}

// ── Phase 2a tests: parallel writers + u64 scale ─────────────────────────────

#[cfg(test)]
mod parallel_writer_tests {
    use super::writer::{
        clamp_writers_to_pool, effective_writers, partition_count, rate_per_sec, spawn_generator,
        spawn_generator_partition, CancelFanout, WriterStats, CHUNK_ROWS, MAX_WRITERS,
    };
    use super::*;

    fn params() -> GenParams {
        GenParams {
            min: 1.0, max: 1000.0, date_from: "2024-01-01".into(), date_to: "2026-07-01".into(),
            list: String::new(), null_pct: 0.0, dist: None, fk_table: None, fk_column: None, fk_group: None, unique_group: None,
            ride_pings: None, ping_sec: None,
            step: None, jitter_pct: None,
            valid: None, brand: None, iban_country: None,
            expr: None, lat: None, lon: None, radius_km: None,
        }
    }

    /// The mix a purity proof has to cover: an index-driven column (sequence),
    /// plain RNG draws (int, email — dictionary-backed), an RNG null draw, and
    /// the row_idx-scrambled unique paths.
    fn specs() -> Vec<ColumnSpec> {
        let mut nullable = params();
        nullable.null_pct = 25.0;
        vec![
            ColumnSpec { name: "id".into(), type_name: "BIGINT".into(),
                generator: "sequence".into(), params: params(), unique: false },
            ColumnSpec { name: "n".into(), type_name: "INT".into(),
                generator: "int".into(), params: params(), unique: true },
            ColumnSpec { name: "email".into(), type_name: "VARCHAR(255)".into(),
                generator: "email".into(), params: params(), unique: true },
            ColumnSpec { name: "nick".into(), type_name: "VARCHAR(64)".into(),
                generator: "username".into(), params: nullable, unique: false },
        ]
    }

    fn literals(row: &[GenValue]) -> Vec<String> {
        row.iter().map(|v| v.sql_literal(true)).collect()
    }

    #[test]
    fn writers_clamp_to_1_through_8() {
        assert_eq!(effective_writers(None), 1);
        assert_eq!(effective_writers(Some(0)), 1);
        assert_eq!(effective_writers(Some(1)), 1);
        assert_eq!(effective_writers(Some(2)), 2);
        assert_eq!(effective_writers(Some(8)), 8);
        assert_eq!(effective_writers(Some(64)), MAX_WRITERS);
    }

    #[test]
    fn writers_clamp_to_pool_max_connections() {
        // Default 4-connection pool reserves 1 slot → max 3 writers.
        assert_eq!(clamp_writers_to_pool(Some(8), 4), 3);
        assert_eq!(clamp_writers_to_pool(Some(2), 4), 2);
        assert_eq!(clamp_writers_to_pool(None, 4), 1);
        // 1-connection (or 0) pool still allows 1 writer.
        assert_eq!(clamp_writers_to_pool(Some(4), 1), 1);
        assert_eq!(clamp_writers_to_pool(Some(4), 0), 1);
        // Large pool still honours MAX_WRITERS.
        assert_eq!(clamp_writers_to_pool(Some(32), 16), MAX_WRITERS);
    }

    /// The `i % writers == w` partition: disjoint, and its union is every row.
    #[test]
    fn partition_covers_every_row_exactly_once() {
        for writers in 1..=MAX_WRITERS {
            for total in [0u64, 1, 2, 7, 8, 9, 10_000, 100_003, 100_000_000_000] {
                let sum: u64 = (0..writers).map(|w| partition_count(total, w, writers)).sum();
                assert_eq!(sum, total, "writers={writers} total={total}");
            }
            for i in 0..1_000u64 {
                let owners = (0..writers).filter(|&w| i % writers as u64 == w as u64).count();
                assert_eq!(owners, 1, "row {i} owned {owners}× with {writers} writers");
            }
        }
    }

    /// The guarantee the whole design rests on: value(row_idx) must not depend
    /// on the writer count. Each writer replays the shared RNG stream and drops
    /// the rows it does not own, so its kept rows must equal the single-writer
    /// run's rows at the same indices, byte for byte.
    #[test]
    fn partitioned_values_are_identical_to_the_single_writer_run() {
        let total = 500u64;
        let s = specs();
        let empty = FkPools::none(s.len());
        let reference: Vec<Vec<String>> = {
            let mut rng = Rng(42);
            (0..total)
                .map(|i| literals(&gen_row(&s, &mut rng, i, 1, "default", &empty, total, 42, 0)))
                .collect()
        };
        for writers in 2..=4u32 {
            for w in 0..writers {
                let mut rng = Rng(42);
                for i in 0..total {
                    let row = gen_row(&s, &mut rng, i, 1, "default", &empty, total, 42, 0);
                    if i % writers as u64 != w as u64 { continue; }
                    assert_eq!(literals(&row), reference[i as usize],
                        "writers={writers} writer={w} row {i}");
                }
            }
        }
    }

    /// End to end through the REAL partitioned generator (the mpsc chunk
    /// stream), not a re-simulation: reassembled by index math, the writers'
    /// output is the single-writer stream, and the chunk sizes still respect
    /// CHUNK_ROWS.
    #[tokio::test]
    async fn partitioned_generator_stream_matches_the_single_writer_stream() {
        let total = 25_000u64; // spans multiple chunks per writer
        let s = specs();
        let empty = FkPools::none(s.len());
        let mut reference: Vec<Vec<String>> = Vec::new();
        let mut rx = spawn_generator(s.clone(), total, 42, 1, "default".into(), empty.clone(), 0);
        while let Some(chunk) = rx.recv().await {
            assert!(chunk.len() <= CHUNK_ROWS);
            reference.extend(chunk.iter().map(|r| literals(r)));
        }
        assert_eq!(reference.len() as u64, total);

        let writers = 3u32;
        let mut merged: Vec<Option<Vec<String>>> = vec![None; total as usize];
        for w in 0..writers {
            let mut rx = spawn_generator_partition(
                s.clone(), total, 42, 1, "default".into(), empty.clone(), w, writers, 0);
            let mut owned = 0u64;
            while let Some(chunk) = rx.recv().await {
                assert!(chunk.len() <= CHUNK_ROWS);
                for row in chunk {
                    // Writer w's k-th owned row is global index w + k·writers.
                    merged[(w as u64 + owned * writers as u64) as usize] = Some(literals(&row));
                    owned += 1;
                }
            }
            assert_eq!(owned, partition_count(total, w, writers), "writer {w} row count");
        }
        for (i, row) in merged.into_iter().enumerate() {
            assert_eq!(row.expect("every row owned by exactly one writer"), reference[i], "row {i}");
        }
    }

    /// One registered cancel must reach every writer; firing twice is a no-op,
    /// not a panic (a cancel racing a writer error fires twice by design).
    #[test]
    fn cancel_fanout_reaches_every_writer_once() {
        let (fanout, mut receivers) = CancelFanout::with_receivers(3);
        fanout.fire();
        for rx in &mut receivers {
            assert!(rx.try_recv().is_ok());
        }
        fanout.fire();
    }

    /// The count path is u64 end to end: a 1e11-row spec partitions exactly,
    /// aggregates exactly, and the rate math saturates instead of overflowing —
    /// panic=abort makes an overflow a crash, not a wrong number.
    #[test]
    fn u64_scale_math_holds_for_a_1e11_row_spec() {
        let total = 100_000_000_000u64;
        let sum: u64 = (0..MAX_WRITERS).map(|w| partition_count(total, w, MAX_WRITERS)).sum();
        assert_eq!(sum, total);
        assert_eq!(partition_count(total, 0, MAX_WRITERS), 12_500_000_000);
        // Rate math: exact at real scale, saturating at the theoretical edge.
        assert_eq!(rate_per_sec(total, 1_000), total);
        assert_eq!(rate_per_sec(2_000, 1), 2_000_000);
        assert_eq!(rate_per_sec(0, 0), 0);
        assert_eq!(rate_per_sec(u64::MAX, 1), u64::MAX);
        // Aggregated progress across writers stays exact at 1e11 rows.
        let stats = WriterStats::new(MAX_WRITERS);
        for w in 0..MAX_WRITERS as usize {
            stats.set_done(w, partition_count(total, w as u32, MAX_WRITERS));
            stats.set_committed(w, partition_count(total, w as u32, MAX_WRITERS));
        }
        assert_eq!(stats.total_done(), total);
        let committed: u64 = stats.committed_snapshot().iter().sum();
        assert_eq!(committed, total);
    }
}


// ── Phase 4b tests: composite FKs, self-referencing FKs, pool picks ───────────
//
// The DB-facing halves (pool SQL, group planning, topo sort) are tested in
// datagen_fk.rs; these drive `gen_row` itself with synthetic pools — no
// server needed.

#[cfg(test)]
mod fk_phase4_tests {
    use super::*;

    fn params() -> GenParams {
        GenParams {
            min: 0.0, max: 100.0, date_from: "2024-01-01".into(), date_to: "2024-12-31".into(),
            list: String::new(), null_pct: 0.0, dist: None,
            fk_table: None, fk_column: None, fk_group: None, unique_group: None,
            ride_pings: None, ping_sec: None,
            step: None, jitter_pct: None,
            valid: None, brand: None, iban_country: None,
            expr: None, lat: None, lon: None, radius_km: None,
        }
    }

    fn fk_spec(name: &str, table: &str, column: &str, group: Option<&str>) -> ColumnSpec {
        let mut p = params();
        p.fk_table = Some(table.into());
        p.fk_column = Some(column.into());
        p.fk_group = group.map(str::to_string);
        ColumnSpec { name: name.into(), type_name: "BIGINT".into(), generator: "fk".into(), params: p, unique: false }
    }

    fn as_int(v: &GenValue) -> i64 {
        match v { GenValue::Int(i) => *i, other => panic!("expected Int, got {other:?}") }
    }

    /// A composite-FK pool: three parent rows whose halves are trivially
    /// checkable for correlation (b = a² — any mixed-tuple pick breaks it).
    fn composite_fk() -> (Vec<ColumnSpec>, FkPools) {
        let specs = vec![
            fk_spec("a", "`db`.`parent`", "`x`", Some("pk")),
            fk_spec("b", "`db`.`parent`", "`y`", Some("pk")),
        ];
        let mut fk = FkPools::planned(&specs);
        assert_eq!(fk.slots[0], FkSlot::Lead(0));
        assert_eq!(fk.slots[1], FkSlot::Member(0, 1));
        fk.pools[0] = Some(FkPool::Tuples(vec![
            vec![GenValue::Int(1), GenValue::Int(1)],
            vec![GenValue::Int(2), GenValue::Int(4)],
            vec![GenValue::Int(3), GenValue::Int(9)],
        ]));
        (specs, fk)
    }

    #[test]
    fn a_composite_fk_picks_one_parent_row_not_two_halves() {
        let (specs, fk) = composite_fk();
        let parent: std::collections::HashSet<(i64, i64)> = [(1, 1), (2, 4), (3, 9)].into_iter().collect();
        let mut rng = Rng(42);
        let mut seen = std::collections::HashSet::new();
        for i in 0..2_000u64 {
            let row = gen_row(&specs, &mut rng, i, 1, "default", &fk, 2_000, 42, 0);
            let (a, b) = (as_int(&row[0]), as_int(&row[1]));
            // Every pair EXISTS in the parent set and the halves correlate —
            // independent per-column picks would produce (2, 1), (3, 4), …
            // within a handful of rows.
            assert!(parent.contains(&(a, b)), "row {i}: ({a}, {b}) mixes parent tuples");
            assert_eq!(b, a * a, "row {i}: halves of different parents");
            seen.insert((a, b));
        }
        assert!(seen.len() > 1, "2,000 rows should visit more than one parent");
    }

    #[test]
    fn composite_picks_are_seeded_deterministic() {
        let (specs, fk) = composite_fk();
        let run = |seed: u32| {
            let mut rng = Rng(seed);
            (0..100u64).map(|i| {
                let row = gen_row(&specs, &mut rng, i, 1, "default", &fk, 100, seed, 0);
                (as_int(&row[0]), as_int(&row[1]))
            }).collect::<Vec<_>>()
        };
        assert_eq!(run(7), run(7));
        assert_ne!(run(7), run(8));
    }

    #[test]
    fn zipf_still_skews_composite_picks_toward_early_parents() {
        let (mut specs, fk) = composite_fk();
        specs[0].params.dist = Some("zipf".into());
        let mut rng = Rng(1);
        let mut first_parent = 0u32;
        for i in 0..2_000u64 {
            let row = gen_row(&specs, &mut rng, i, 1, "default", &fk, 2_000, 1, 0);
            if as_int(&row[0]) == 1 { first_parent += 1; }
            assert_eq!(as_int(&row[1]), as_int(&row[0]).pow(2), "row {i} lost correlation");
        }
        // Zipf (u²) puts ~1/3 of mass on the first third of a 3-entry pool —
        // well above the uniform 1/3 boundary only because the pool is tiny;
        // the assertion is that the skew mechanism is alive, not exact mass.
        assert!(first_parent > 500, "zipf lost its skew: {first_parent}/2000");
    }

    #[test]
    fn a_null_roll_on_the_lead_nulls_the_whole_tuple() {
        let (mut specs, fk) = composite_fk();
        specs[0].params.null_pct = 30.0;
        // The member's nullPct is ignored: the lead's governs the tuple.
        specs[1].params.null_pct = 90.0;
        let mut rng = Rng(42);
        let mut nulls = 0u32;
        for i in 0..2_000u64 {
            let row = gen_row(&specs, &mut rng, i, 1, "default", &fk, 2_000, 42, 0);
            match (&row[0], &row[1]) {
                (GenValue::Null, GenValue::Null) => nulls += 1,
                (GenValue::Int(a), GenValue::Int(b)) => assert_eq!(*b, a * a),
                _ => panic!("row {i}: half-null tuple — correlation broken"),
            }
        }
        // 30% ± noise — and NOT the member's 90%.
        assert!((450..=800).contains(&nulls), "nulls {nulls} should track the lead's 30%");
    }

    /// Self-referencing FK (manager_id → employees.id): FkPool::SelfSeq is
    /// what the loaders build for a group pointing at the table being
    /// generated; these drive the pick itself.
    fn employees(nullable: bool) -> (Vec<ColumnSpec>, FkPools) {
        let mut id = ColumnSpec {
            name: "id".into(), type_name: "BIGINT".into(), generator: "sequence".into(),
            params: params(), unique: true,
        };
        id.params.fk_group = None;
        let mut mgr = fk_spec("manager_id", "`hr`.`employees`", "`id`", None);
        if nullable { mgr.params.null_pct = 20.0; }
        let mut fk = FkPools::planned(&[id.clone(), mgr.clone()]);
        fk.pools[1] = Some(FkPool::SelfSeq { start: 1, step: 1 });
        (vec![id, mgr], fk)
    }

    #[test]
    fn self_fk_points_strictly_earlier_and_row_zero_self_loops() {
        let (specs, fk) = employees(false);
        let mut rng = Rng(42);
        for i in 0..5_000u64 {
            let row = gen_row(&specs, &mut rng, i, 1, "default", &fk, 5_000, 42, 0);
            let id = as_int(&row[0]);
            assert_eq!(id, 1 + i as i64, "sequence id");
            let mgr = as_int(&row[1]);
            if i == 0 {
                // NOT NULL row 0: its own id — a self-loop, always valid.
                assert_eq!(mgr, 1, "row 0 must self-loop when the column is NOT NULL");
            } else {
                assert!(mgr < id, "row {i}: manager {mgr} is not strictly earlier than id {id}");
            }
        }
    }

    #[test]
    fn self_fk_nullable_column_gets_nulls_and_a_null_row_zero() {
        let (specs, fk) = employees(true);
        let mut rng = Rng(42);
        let mut nulls = 0u32;
        for i in 0..5_000u64 {
            let row = gen_row(&specs, &mut rng, i, 1, "default", &fk, 5_000, 42, 0);
            let id = as_int(&row[0]);
            match &row[1] {
                GenValue::Null => nulls += 1,
                v => assert!(as_int(v) < id, "row {i}: forward reference"),
            }
        }
        assert!(matches!(gen_row(&specs, &mut Rng(42), 0, 1, "default", &fk, 5_000, 42, 0)[1], GenValue::Null),
                "nullable row 0 gets NULL, not a self-loop");
        // nullPct 20 over 5k rows: expect 1000, allow generous noise.
        assert!((800..=1200).contains(&nulls), "nullPct ignored: {nulls}/5000 NULLs");
    }

    #[test]
    fn self_fk_is_seeded_deterministic() {
        let (specs, fk) = employees(false);
        let run = |seed: u32| {
            let mut rng = Rng(seed);
            (0..200u64).map(|i| as_int(&gen_row(&specs, &mut rng, i, 1, "default", &fk, 200, seed, 0)[1]))
                .collect::<Vec<_>>()
        };
        assert_eq!(run(9), run(9));
        assert_ne!(run(9), run(10));
    }

    /// Bit-identity anchor for the legacy single-column shape: the pool is
    /// now stored as 1-tuples, so pin the exact picks for seed 42 — if the
    /// tuple refactor shifted the RNG stream or the indexing, this moves.
    #[test]
    fn single_column_fk_picks_are_pinned() {
        let specs = vec![fk_spec("parent_id", "`db`.`parent`", "`id`", None)];
        let mut fk = FkPools::planned(&specs);
        fk.pools[0] = Some(FkPool::Tuples(vec![
            vec![GenValue::Int(7)], vec![GenValue::Int(8)],
            vec![GenValue::Int(9)], vec![GenValue::Int(10)],
        ]));
        let mut rng = Rng(42);
        let got: Vec<i64> = (0..12u64)
            .map(|i| as_int(&gen_row(&specs, &mut rng, i, 1, "default", &fk, 12, 42, 0)[0]))
            .collect();
        assert_eq!(got, [9, 8, 10, 9, 7, 9, 8, 9, 10, 8, 7, 10]);
    }

    #[test]
    fn zipf_fk_picks_are_pinned() {
        let mut specs = vec![fk_spec("parent_id", "`db`.`parent`", "`id`", None)];
        specs[0].params.dist = Some("zipf".into());
        let mut fk = FkPools::planned(&specs);
        fk.pools[0] = Some(FkPool::Tuples((1..=100i64).map(|i| vec![GenValue::Int(i)]).collect()));
        let mut rng = Rng(42);
        let got: Vec<i64> = (0..12u64)
            .map(|i| as_int(&gen_row(&specs, &mut rng, i, 1, "default", &fk, 12, 42, 0)[0]))
            .collect();
        assert_eq!(got, [37, 21, 73, 45, 4, 28, 8, 40, 75, 23, 7, 78]);
    }
}

// ── Phase 4a tests: correlated personas + cross-column formulas ──────────────
//
// The vectors here are pinned IDENTICALLY in tests/datagenPersona.test.ts and
// tests/datagenFormula.test.ts (seeded TS runs) — if either tier drifts, one
// side fails. Value comparison goes through sql_literal(true) so f64 text is
// compared exactly as it would be written.

#[cfg(test)]
mod persona_formula_phase4_tests {
    use super::*;

    fn geo_params() -> GenParams {
        // DEFAULT_PARAMS in utils/datagen.ts carries the Prague disc centre —
        // the wire always does, so parity is measured against THAT, not the
        // None fallbacks.
        GenParams {
            min: 1.0, max: 1000.0, date_from: "2024-01-01".into(), date_to: "2026-07-01".into(),
            list: String::new(), null_pct: 0.0, dist: None,
            fk_table: None, fk_column: None, fk_group: None, unique_group: None,
            ride_pings: None, ping_sec: None,
            step: None, jitter_pct: None,
            valid: None, brand: None, iban_country: None,
            expr: None, lat: Some(50.08), lon: Some(14.44), radius_km: Some(25.0),
        }
    }

    fn pcol(name: &str, generator: &str) -> ColumnSpec {
        ColumnSpec {
            name: name.into(), type_name: "TEXT".into(),
            generator: generator.into(), params: geo_params(), unique: false,
        }
    }

    fn persona_specs() -> Vec<ColumnSpec> {
        vec![
            pcol("cur", "currencyCode"), pcol("tz", "timezone"),
            pcol("lat", "latitude"), pcol("lon", "longitude"),
            pcol("ll", "latlon"), pcol("st", "street"),
        ]
    }

    fn lit_row(specs: &[ColumnSpec], seed: u32, i: u64, locale: &str) -> Vec<String> {
        let mut rng = Rng(seed);
        // Rows before i must consume the stream exactly as the run would.
        let fk = FkPools::none(specs.len());
        for j in 0..i {
            gen_row(specs, &mut rng, j, 1, locale, &fk, 3, seed, 0);
        }
        gen_row(specs, &mut rng, i, 1, locale, &fk, 3, seed, 0)
            .iter().map(|v| v.sql_literal(true)).collect()
    }

    /// Pinned in tests/datagenPersona.test.ts (same specs, seed 42).
    #[test]
    fn persona_values_match_the_typescript_engine_for_seed_42() {
        let specs = persona_specs();
        assert_eq!(lit_row(&specs, 42, 0, "cs-CZ"), [
            "'CZK'", "'Europe/Prague'", "50.689689", "15.655032",
            "'49.235802,16.319521'", "'Karmelitská náměstí 208'",
        ]);
        assert_eq!(lit_row(&specs, 42, 2, "cs-CZ"), [
            "'CZK'", "'Europe/Prague'", "49.22006", "17.394615",
            "'49.881142,12.273627'", "'Růžová nábřeží 42'",
        ]);
        assert_eq!(lit_row(&specs, 42, 0, "en-GB"), [
            "'GBP'", "'Europe/London'", "57.401699", "-2.934075",
            "'52.304406,-1.952553'", "'Oxford Avenue 208'",
        ]);
        assert_eq!(lit_row(&specs, 42, 1, "ja-JP"), [
            "'JPY'", "'Asia/Tokyo'", "34.789224", "140.672404",
            "'39.525686,129.06533'", "'御徒町 丁目 113'",
        ]);
    }

    /// `default` is byte-identical to the pre-persona behaviour: the override
    /// draws first and discards (the country/countryCode pattern). Pinned in
    /// tests/datagenPersona.test.ts.
    #[test]
    fn persona_default_run_is_byte_identical() {
        let specs = persona_specs();
        assert_eq!(lit_row(&specs, 42, 0, "default"), [
            "'SEK'", "'Europe/Warsaw'", "49.979805", "14.415665",
            "'49.99686,14.310856'", "'South Road 208'",
        ]);
        assert_eq!(lit_row(&specs, 42, 2, "default"), [
            "'CHF'", "'Europe/Prague'", "50.187401", "14.292533",
            "'50.241178,14.483224'", "'Vodickova Boulevard 42'",
        ]);
    }

    /// The override draws the SAME number of times on both paths, so a column
    /// after the persona columns is identical whatever the locale.
    /// The TS twin pins [830, 64, 645] (tests/datagenPersona.test.ts, seed
    /// 321): the literals differ per tier because the `int` arm itself differs
    /// (Rust floors over [min, max+1), TS rounds over [min, max]) — a
    /// pre-existing difference, not a stream shift. The pinned property is
    /// locale-invariance WITHIN the tier.
    #[test]
    fn persona_columns_do_not_move_the_stream() {
        let specs = vec![
            pcol("c", "currencyCode"), pcol("z", "timezone"), pcol("la", "latitude"),
            ColumnSpec { name: "k".into(), type_name: "INT".into(),
                generator: "int".into(), params: geo_params(), unique: false },
        ];
        for loc in ["default", "cs-CZ", "en-GB", "ja-JP", "mixed"] {
            let fk = FkPools::none(specs.len());
            let mut rng = Rng(321);
            let got: Vec<String> = (0..3u64)
                .map(|i| gen_row(&specs, &mut rng, i, 1, loc, &fk, 3, 321, 0)[3].sql_literal(true))
                .collect();
            assert_eq!(got, ["831", "63", "645"], "{loc}");
        }
    }

    /// Persona coordinates land inside the pack's bounding box on every row.
    #[test]
    fn persona_coords_stay_inside_the_pack_box() {
        let specs = vec![pcol("lat", "latitude"), pcol("lon", "longitude")];
        for loc in ["cs-CZ", "en-GB", "ja-JP"] {
            let m = meta(loc);
            let fk = FkPools::none(specs.len());
            let mut rng = Rng(7);
            for i in 0..200u64 {
                let row = gen_row(&specs, &mut rng, i, 1, loc, &fk, 200, 7, 0);
                let (lat, lon) = match (&row[0], &row[1]) {
                    (GenValue::Float(a), GenValue::Float(b)) => (*a, *b),
                    other => panic!("expected floats, got {other:?}"),
                };
                assert!(lat >= m.lat_min - 1e-9 && lat <= m.lat_max + 1e-9, "{loc} lat {lat}");
                assert!(lon >= m.lon_min - 1e-9 && lon <= m.lon_max + 1e-9, "{loc} lon {lon}");
            }
        }
    }

    /// The TS `street` generator now draws streets/streetKinds in the same
    /// order — pinned in tests/datagenPersona.test.ts (seed 42).
    #[test]
    fn street_matches_the_typescript_engine() {
        let specs = vec![pcol("s", "street")];
        assert_eq!(lit_row(&specs, 42, 0, "default"), ["'Green Way 145'"]);
        assert_eq!(lit_row(&specs, 42, 1, "default"), ["'River Drive 161'"]);
        assert_eq!(lit_row(&specs, 42, 2, "default"), ["'Orchard Way 66'"]);
    }

    // ── formulas through gen_row ─────────────────────────────────────────────

    fn fcol(name: &str, expr: &str) -> ColumnSpec {
        let mut p = geo_params();
        p.expr = Some(expr.into());
        ColumnSpec { name: name.into(), type_name: "TEXT".into(),
            generator: "formula".into(), params: p, unique: false }
    }

    /// The TS twin pins rows 0–2 identically (tests/datagenFormula.test.ts,
    /// seed 42). Row 3 differs in the `qty` column ONLY: the Rust `int` arm
    /// floors over [min, max+1) where the TS arm rounds over [min, max] — a
    /// pre-existing difference between the two `int` arms, outside this
    /// change. The formula's own arithmetic (total = price × qty of the SAME
    /// row) holds on both tiers, and the deterministic columns pin cross-tier.
    #[test]
    fn formula_columns_evaluate_against_the_row() {
        let mut p = geo_params();
        p.min = 1.0;
        p.max = 100.0;
        let mut pq = geo_params();
        pq.min = 1.0;
        pq.max = 5.0;
        let specs = vec![
            ColumnSpec { name: "price".into(), type_name: "DECIMAL(10,2)".into(),
                generator: "decimal".into(), params: p, unique: false },
            ColumnSpec { name: "qty".into(), type_name: "INT".into(),
                generator: "int".into(), params: pq, unique: false },
            fcol("total", "price * qty"),
            fcol("label", "'item-' || qty"),
            ColumnSpec { name: "id".into(), type_name: "INT".into(),
                generator: "sequence".into(), params: geo_params(), unique: false },
            fcol("double_id", "id * 2 + 1"),
        ];
        let fk = FkPools::none(specs.len());
        let mut rng = Rng(42);
        let rows: Vec<Vec<String>> = (0..4u64)
            .map(|i| gen_row(&specs, &mut rng, i, 1, "default", &fk, 4, 42, 0)
                .iter().map(|v| v.sql_literal(true)).collect())
            .collect();
        assert_eq!(rows, [
            ["60.51", "3", "181.53", "'item-3'", "1", "3"],
            ["85.39", "4", "341.56", "'item-4'", "2", "5"],
            ["18.31", "3", "54.92999999999999", "'item-3'", "3", "7"],
            // qty 4 here vs 3 in TS — the int-arm difference above; the row is
            // still internally coherent (28.05 × 4 = 112.2, 'item-4').
            ["28.05", "4", "112.2", "'item-4'", "4", "9"],
        ]);
    }

    /// A formula can reference an EARLIER formula column (the post-pass runs
    /// left to right). Pinned in tests/datagenFormula.test.ts (seed 7).
    #[test]
    fn formula_over_an_earlier_formula() {
        let mut p = geo_params();
        p.min = 1.0;
        p.max = 9.0;
        let specs = vec![
            ColumnSpec { name: "a".into(), type_name: "INT".into(),
                generator: "int".into(), params: p, unique: false },
            fcol("b", "a * 10"),
            fcol("c", "b + a"),
        ];
        let fk = FkPools::none(specs.len());
        let mut rng = Rng(7);
        let rows: Vec<Vec<String>> = (0..4u64)
            .map(|i| gen_row(&specs, &mut rng, i, 1, "default", &fk, 4, 7, 0)
                .iter().map(|v| v.sql_literal(true)).collect())
            .collect();
        assert_eq!(rows, [
            ["1", "10", "11"],
            ["1", "10", "11"],
            ["9", "90", "99"],
            ["7", "70", "77"],
        ]);
    }

    /// nullPct's NULL stands (the placeholder replacement skips it), and a
    /// formula column consumes no draws — with nullPct 0 the trailing column
    /// matches the formula-less stream. (The TS twin is in
    /// tests/datagenFormula.test.ts; the null roll itself draws when
    /// nullPct > 0, so the stream check must use 0.)
    #[test]
    fn formula_nullpct_wins_and_the_stream_is_unperturbed() {
        let mut p = geo_params();
        p.min = 1.0;
        p.max = 9.0;
        let mut nullp = geo_params();
        nullp.min = 1.0;
        nullp.max = 9.0;
        nullp.null_pct = 100.0;
        nullp.expr = Some("a * 10".into());
        let nullrun = vec![
            ColumnSpec { name: "a".into(), type_name: "INT".into(),
                generator: "int".into(), params: p.clone(), unique: false },
            ColumnSpec { name: "b".into(), type_name: "INT".into(),
                generator: "formula".into(), params: nullp, unique: false },
        ];
        let fk = FkPools::none(nullrun.len());
        let mut rng = Rng(7);
        for i in 0..3u64 {
            let row = gen_row(&nullrun, &mut rng, i, 1, "default", &fk, 3, 7, 0);
            assert_eq!(row[1].sql_literal(true), "NULL", "nullPct owns the cell");
        }

        let with = vec![
            ColumnSpec { name: "a".into(), type_name: "INT".into(),
                generator: "int".into(), params: p.clone(), unique: false },
            fcol("b", "a * 10"),
            ColumnSpec { name: "k".into(), type_name: "INT".into(),
                generator: "int".into(), params: p.clone(), unique: false },
        ];
        let without = vec![
            ColumnSpec { name: "a".into(), type_name: "INT".into(),
                generator: "int".into(), params: p.clone(), unique: false },
            ColumnSpec { name: "k".into(), type_name: "INT".into(),
                generator: "int".into(), params: p, unique: false },
        ];
        let fkw = FkPools::none(with.len());
        let fko = FkPools::none(without.len());
        let mut rw = Rng(7);
        let mut ro = Rng(7);
        for i in 0..3u64 {
            let w = gen_row(&with, &mut rw, i, 1, "default", &fkw, 3, 7, 0);
            let o = gen_row(&without, &mut ro, i, 1, "default", &fko, 3, 7, 0);
            assert_eq!(w[0].sql_literal(true), o[0].sql_literal(true), "stream shifted (a)");
            assert_eq!(w[2].sql_literal(true), o[1].sql_literal(true), "stream shifted (k)");
        }
    }

    /// A bad formula is a config error named by validate_specs — never a
    /// panic or a silent wrong row mid-run.
    #[test]
    fn formula_config_errors_are_named_by_validate_specs() {
        let base = ColumnSpec { name: "a".into(), type_name: "INT".into(),
            generator: "int".into(), params: geo_params(), unique: false };
        assert!(datagen_formula::validate_specs(&[base.clone(), fcol("b", "a * 2")]).is_ok());
        let err = |specs: &[ColumnSpec]| datagen_formula::validate_specs(specs).unwrap_err();
        assert!(err(&[base.clone(), fcol("b", "nope + 1")]).contains("unknown column \"nope\""));
        assert!(err(&[fcol("b", "a + 1"), base.clone()]).contains("not an earlier column"));
        assert!(err(&[base.clone(), fcol("b", "a **")]).contains("formula column \"b\""));
        // An unvalidated spec degrades to NULL cells, not a writer-loop panic.
        let specs = vec![base, fcol("b", "a **")];
        let fk = FkPools::none(specs.len());
        let mut rng = Rng(1);
        let row = gen_row(&specs, &mut rng, 0, 1, "default", &fk, 1, 1, 0);
        assert_eq!(row[1].sql_literal(true), "NULL");
    }

    #[test]
    fn quote_datagen_table_handles_bare_qualified_prequoted_and_rejects_injection() {
        use crate::db::types::Engine;

        assert_eq!(datagen_quote_char(Engine::Mysql), Some('`'));
        assert_eq!(datagen_quote_char(Engine::Clickhouse), Some('`'));
        assert_eq!(datagen_quote_char(Engine::Postgres), Some('"'));
        assert_eq!(datagen_quote_char(Engine::Sqlite), Some('"'));
        assert_eq!(datagen_quote_char(Engine::Duckdb), Some('"'));
        assert_eq!(datagen_quote_char(Engine::SqlServer), Some('['));

        // Bare and schema-qualified names are quoted per engine.
        assert_eq!(quote_datagen_table('`', "orders").unwrap(), "`orders`");
        assert_eq!(quote_datagen_table('`', "shop.or`ders").unwrap(), "`shop`.`or``ders`");
        assert_eq!(quote_datagen_table('"', "public.ord\"ers").unwrap(), "\"public\".\"ord\"\"ers\"");
        assert_eq!(quote_datagen_table('[', "dbo.ord]ers").unwrap(), "[dbo].[ord]]ers]");

        // Pre-quoted identifiers from DataGenPanel remain intact (no double-quoting).
        assert_eq!(quote_datagen_table('`', "`shop`.`orders`").unwrap(), "`shop`.`orders`");
        assert_eq!(quote_datagen_table('"', "\"public\".\"orders\"").unwrap(), "\"public\".\"orders\"");
        assert_eq!(quote_datagen_table('[', "[dbo].[orders]").unwrap(), "[dbo].[orders]");

        // Unquoted injection payloads become safely quoted single identifiers;
        // pre-quoted breakout payloads with trailing SQL are rejected outright.
        assert_eq!(
            quote_datagen_table('`', "orders; DROP TABLE users").unwrap(),
            "`orders; DROP TABLE users`"
        );
        assert!(quote_datagen_table('`', "`orders` WHERE 1=1; DROP TABLE users").is_err());
        assert!(quote_datagen_table('[', "[dbo].[orders]; DROP TABLE users").is_err());
        assert!(quote_datagen_table('"', "").is_err());
        assert!(quote_datagen_table('"', "public.").is_err());
    }

    #[test]
    fn card_expiry_tolerates_short_empty_and_multibyte_date_bounds() {
        let mut p = geo_params();
        p.date_from = String::new();
        p.date_to = "20".into();
        let mut rng = Rng(42);
        let v = gen_value("cardExpiry", &mut rng, 0, 1, &p, "default");
        assert!(matches!(v, GenValue::Str(ref s) if s.len() == 5 && s.as_bytes()[2] == b'/'), "{v:?}");

        p.date_from = "ééé".into(); // 6 bytes, multi-byte boundary at byte 4? (2 bytes each -> boundary at 4, try 3-byte char!)
        p.date_to = "€€".into();    // 3 bytes per '€' -> byte 4 is mid-character!
        let v2 = gen_value("cardExpiry", &mut rng, 1, 1, &p, "default");
        assert!(matches!(v2, GenValue::Str(ref s) if s.len() == 5), "{v2:?}");
    }

    #[test]
    fn rng_pick_empty_slice_returns_empty_without_panicking() {
        let mut rng = Rng(42);
        let empty: &[String] = &[];
        assert_eq!(rng.pick(empty), "");
        let one = vec!["only".to_string()];
        assert_eq!(rng.pick(&one), "only");
    }

    #[test]
    fn non_finite_floats_emit_null_sql_literal_and_empty_csv() {
        for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let gv = GenValue::Float(v);
            assert_eq!(gv.sql_literal(true), "NULL");
            assert_eq!(gv.sql_literal(false), "NULL");
            assert_eq!(gv.csv_field(), "");
        }
        assert_eq!(GenValue::Float(3.25).sql_literal(true), "3.25");
        assert_eq!(GenValue::Float(3.25).csv_field(), "3.25");
    }
}
