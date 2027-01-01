/// Seeded PRNG (mulberry32), generated value representation, SQL literal / CSV
/// emitters, and bounded thread-local parse/ride caches for the data generator.
use super::GenParams;

// ── Seeded RNG — mulberry32, bit-identical to utils/datagen.ts ───────────────

pub(super) struct Rng(pub(super) u32);

impl Rng {
    pub(super) fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6D2B_79F5);
        let a = self.0;
        let mut t = (a ^ (a >> 15)).wrapping_mul(1 | a);
        t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
        ((t ^ (t >> 14)) as f64) / 4_294_967_296.0
    }

    pub(super) fn int(&mut self, min: i64, max: i64) -> i64 {
        (self.next() * ((max - min + 1) as f64)).floor() as i64 + min
    }

    pub(super) fn pick<'a>(&mut self, arr: &'a [String]) -> &'a str {
        if arr.is_empty() {
            return "";
        }
        let idx = ((self.next() * arr.len() as f64).floor() as usize).min(arr.len() - 1);
        &arr[idx]
    }
}

/// Shaped unit sample in [0,1): normal clusters mid-range, zipf skews low.
pub(super) fn shaped_unit(rng: &mut Rng, dist: Option<&str>) -> f64 {
    match dist {
        Some("normal") => {
            // Box-Muller, clamped to [0,1), mean 0.5
            let u1 = (rng.next()).max(1e-9);
            let u2 = rng.next();
            let z = (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos();
            (0.5 + z / 6.0).clamp(0.0, 0.999_999)
        }
        Some("zipf") => {
            // squared → heavy weight toward the low end
            let u = rng.next();
            u * u
        }
        _ => rng.next(),
    }
}

// ── Values ────────────────────────────────────────────────────────────────────

// pub(crate): datagen_fk's pool tuples and datagen_formula hold these.
#[derive(Debug, Clone)]
pub(crate) enum GenValue {
    Null,
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
}

impl GenValue {
    #[cfg(test)] // the hot path uses sql_literal_into; tests assert via this wrapper
    pub(super) fn sql_literal(&self, mysql: bool) -> String {
        let mut out = String::new();
        self.sql_literal_into(mysql, &mut out);
        out
    }

    /// Append the literal to `out` — the hot-loop form (WP-11 11.2): the
    /// insert builder used to allocate one String per value per row.
    pub(super) fn sql_literal_into(&self, mysql: bool, out: &mut String) {
        use std::fmt::Write;
        match self {
            GenValue::Null => out.push_str("NULL"),
            GenValue::Int(i) => {
                let _ = write!(out, "{i}");
            }
            GenValue::Float(f) => {
                if f.is_finite() {
                    let _ = write!(out, "{f}");
                } else {
                    out.push_str("NULL");
                }
            }
            GenValue::Bool(b) => out.push_str(if *b { "TRUE" } else { "FALSE" }),
            GenValue::Str(s) => {
                // MySQL honors backslash escapes in literals; PG (standard
                // conforming strings) treats them literally.
                out.push('\'');
                for ch in s.chars() {
                    match ch {
                        '\'' => out.push_str("''"),
                        '\\' if mysql => out.push_str("\\\\"),
                        c => out.push(c),
                    }
                }
                out.push('\'');
            }
        }
    }

    /// CSV field for PostgreSQL COPY … FROM STDIN WITH (FORMAT csv).
    /// Unquoted empty = NULL; strings quoted with `"` doubling.
    pub(super) fn csv_field(&self) -> String {
        match self {
            GenValue::Null => String::new(),
            GenValue::Int(i) => i.to_string(),
            GenValue::Float(f) => {
                if f.is_finite() {
                    f.to_string()
                } else {
                    String::new()
                }
            }
            GenValue::Bool(b) => {
                if *b {
                    "true".into()
                } else {
                    "false".into()
                }
            }
            GenValue::Str(s) => format!("\"{}\"", s.replace('"', "\"\"")),
        }
    }

    pub(super) fn to_json(&self) -> serde_json::Value {
        match self {
            GenValue::Null => serde_json::Value::Null,
            GenValue::Int(i) => serde_json::json!(i),
            GenValue::Float(f) => crate::db::types::json_f64(*f),
            GenValue::Bool(b) => serde_json::json!(b),
            GenValue::Str(s) => serde_json::json!(s),
        }
    }
}

// ── Per-cell config parse memos (WP-11 11.1b) ───────────────────────────────
//
// `choice` re-split/re-parsed its weighted list string and `date`/`timestamp`
// re-parsed date_from/date_to through chrono FOR EVERY CELL. The parsed forms
// are memoized per thread, keyed by the config strings themselves (a string
// compare per cell instead of a parse; maps because several columns of the
// same kind alternate within one row). Content-keyed, so pooled generator
// threads can never serve a stale entry, and no RNG is involved, so seeded
// output is unchanged.
type WeightedChoiceList = std::rc::Rc<Vec<(String, f64)>>;
type ChoiceCacheMap = std::collections::HashMap<String, WeightedChoiceList>;

const CACHE_MAX_ENTRIES: usize = 1024;

thread_local! {
    static DATE_RANGE_CACHE: std::cell::RefCell<std::collections::HashMap<(String, String), (i64, i64)>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static CHOICE_CACHE: std::cell::RefCell<ChoiceCacheMap> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

pub(super) fn date_range_ms(p: &GenParams) -> (i64, i64) {
    DATE_RANGE_CACHE.with_borrow_mut(|cache| {
        if let Some(r) = cache.get(&(p.date_from.clone(), p.date_to.clone())) {
            return *r;
        }
        let parse = |s: &str, suffix: &str| {
            chrono::NaiveDateTime::parse_from_str(&format!("{s}{suffix}"), "%Y-%m-%d %H:%M:%S")
                .map(|d| d.and_utc().timestamp_millis())
                .unwrap_or(0)
        };
        let r = (
            parse(&p.date_from, " 00:00:00"),
            parse(&p.date_to, " 23:59:59"),
        );
        if cache.len() >= CACHE_MAX_ENTRIES {
            cache.clear();
        }
        cache.insert((p.date_from.clone(), p.date_to.clone()), r);
        r
    })
}

/// The parsed weighted list of a `choice` column — "a:70, b:25, c:5" →
/// weighted; plain "a,b,c" → uniform. Memoized per list string.
pub(super) fn choice_list(list: &str) -> std::rc::Rc<Vec<(String, f64)>> {
    CHOICE_CACHE.with_borrow_mut(|cache| {
        if let Some(v) = cache.get(list) {
            return v.clone();
        }
        let parsed: Vec<(String, f64)> = list
            .split(',')
            .filter_map(|s| {
                let s = s.trim();
                if s.is_empty() {
                    return None;
                }
                match s.rsplit_once(':') {
                    Some((v, w)) => w
                        .trim()
                        .parse::<f64>()
                        .ok()
                        .map(|w| (v.trim().to_string(), w)),
                    None => Some((s.to_string(), 1.0)),
                }
            })
            .collect();
        let rc = std::rc::Rc::new(parsed);
        if cache.len() >= CACHE_MAX_ENTRIES {
            cache.clear();
        }
        cache.insert(list.to_string(), rc.clone());
        rc
    })
}

pub(super) fn rand_date_ms(rng: &mut Rng, p: &GenParams) -> i64 {
    let (from, to) = date_range_ms(p);
    from + (rng.next() * ((to - from).max(1) as f64)) as i64
}

pub(super) fn fmt_ms(ms: i64, with_time: bool) -> String {
    let dt = chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_else(|| chrono::DateTime::from_timestamp_millis(0).unwrap());
    dt.format(if with_time {
        "%Y-%m-%d %H:%M:%S"
    } else {
        "%Y-%m-%d"
    })
    .to_string()
}

// ── Vehicle tracks — port of utils/rideTracks.ts (keep the math in sync) ──────
//
// Routes are the SAME real OSRM road geometry the frontend bundles, embedded
// once from db/nyc_routes.json (generated together with src/assets/nycRoutes.ts)
// so cars follow real streets and preview matches the insert.

type Pt = (f64, f64); // (lat, lon)

const R_EARTH_M: f64 = 6_371_000.0;

fn ride_routes() -> &'static Vec<Vec<Pt>> {
    static ROUTES: std::sync::OnceLock<Vec<Vec<Pt>>> = std::sync::OnceLock::new();
    ROUTES.get_or_init(|| {
        let raw: Vec<Vec<[f64; 2]>> =
            serde_json::from_str(include_str!("../../db/nyc_routes.json"))
                .expect("nyc_routes.json is valid");
        raw.into_iter()
            .map(|r| r.into_iter().map(|p| (p[0], p[1])).collect())
            .collect()
    })
}

#[derive(Clone, Copy)]
pub(super) struct RidePing {
    pub(super) car_id:      i64,
    pub(super) lat:         f64,
    pub(super) lon:         f64,
    pub(super) speed_kmh:   f64,
    pub(super) heading_deg: i64,
    pub(super) epoch_sec:   i64,
}

// ── Ride caches (WP-11 11.1a) ────────────────────────────────────────────────
//
// Every `ride*` column used to call ride_ping(row_idx) independently, and each
// call rebuilt the route (clone of the point vec + cumulative distances) and
// re-simulated all k prior pings — a 7-column GPS table was
// O(rows × pings × columns). The generator runs one row after another on one
// thread, so three thread-locals make it O(rows):
//   • the route, keyed by ride_idx (consecutive rows share a ride);
//   • the travelled distance at ping k, so row N+1 advances ONE step;
//   • the finished ping, keyed by row (the row's 7 ride columns share it).
// Keys carry the parameters they depend on: generator threads may be pooled,
// so a later run with different params must never see a stale entry. All
// inputs are deterministic (no RNG draw), so caching cannot change output.
type RideDistEntry = ((u32, u32, u64, u64), f64);
type RidePingEntry = ((u64, u64, u64, i64), RidePing);

thread_local! {
    static RIDE_ROUTE: std::cell::RefCell<Option<(u32, RideRoute)>> =
        const { std::cell::RefCell::new(None) };
    /// (ride_idx, k, pings, ping_sec bits) → distance travelled at ping k.
    static RIDE_D: std::cell::Cell<Option<RideDistEntry>> =
        const { std::cell::Cell::new(None) };
    /// (row_idx, pings, ping_sec bits, base_epoch) → the row's ping.
    static RIDE_PING_CACHE: std::cell::Cell<Option<RidePingEntry>> =
        const { std::cell::Cell::new(None) };
    /// date_from → base epoch (chrono parse memo).
    static RIDE_EPOCH: std::cell::RefCell<Option<(String, i64)>> =
        const { std::cell::RefCell::new(None) };
}

/// 2-integer hash → u32, matching hash01 in utils/rideTracks.ts bit-for-bit.
fn ride_hash_u32(a: u32, b: u32) -> u32 {
    let mut x = a.wrapping_mul(0x9e37_79b1) ^ b;
    x = (x ^ 61) ^ (x >> 16);
    x = x.wrapping_add(x << 3);
    x ^= x >> 4;
    x = x.wrapping_mul(0x27d4_eb2d);
    x ^ (x >> 15)
}

fn ride_hash01(a: u32, b: u32) -> f64 {
    ride_hash_u32(a, b) as f64 / 4_294_967_296.0
}

fn ride_haversine_m(a: Pt, b: Pt) -> f64 {
    let d2r = std::f64::consts::PI / 180.0;
    let d_lat = (b.0 - a.0) * d2r;
    let d_lon = (b.1 - a.1) * d2r;
    let s = (d_lat / 2.0).sin().powi(2)
        + (a.0 * d2r).cos() * (b.0 * d2r).cos() * (d_lon / 2.0).sin().powi(2);
    2.0 * R_EARTH_M * s.sqrt().min(1.0).asin()
}

fn ride_bearing_deg(a: Pt, b: Pt) -> f64 {
    let d2r = std::f64::consts::PI / 180.0;
    let y = ((b.1 - a.1) * d2r).sin() * (b.0 * d2r).cos();
    let x = (a.0 * d2r).cos() * (b.0 * d2r).sin()
        - (a.0 * d2r).sin() * (b.0 * d2r).cos() * ((b.1 - a.1) * d2r).cos();
    (y.atan2(x) / d2r + 360.0) % 360.0
}

struct RideRoute {
    pts: Vec<Pt>,
    cum: Vec<f64>,
    len: f64,
}

fn ride_route_for(ride_idx: u32) -> RideRoute {
    let routes = ride_routes();
    let base = &routes[(ride_hash_u32(ride_idx, 1) as usize) % routes.len()];
    let mut pts: Vec<Pt> = base.clone();
    if ride_hash_u32(ride_idx, 2) & 1 == 1 {
        pts.reverse();
    }
    let mut cum = vec![0.0f64];
    for i in 1..pts.len() {
        cum.push(cum[i - 1] + ride_haversine_m(pts[i - 1], pts[i]));
    }
    let len = *cum.last().unwrap();
    RideRoute { pts, cum, len }
}

fn ride_at(r: &RideRoute, d: f64) -> (f64, f64, f64) {
    let dd = d.max(0.0).min(r.len);
    let mut seg = 0usize;
    while seg < r.cum.len() - 2 && r.cum[seg + 1] < dd {
        seg += 1;
    }
    let a = r.pts[seg];
    let b = if seg + 1 < r.pts.len() {
        r.pts[seg + 1]
    } else {
        r.pts[seg]
    };
    let seg_len = (if seg + 1 < r.cum.len() {
        r.cum[seg + 1]
    } else {
        r.cum[seg]
    }) - r.cum[seg];
    let f = if seg_len > 0.0 {
        (dd - r.cum[seg]) / seg_len
    } else {
        0.0
    };
    (
        a.0 + (b.0 - a.0) * f,
        a.1 + (b.1 - a.1) * f,
        ride_bearing_deg(a, b),
    )
}

fn ride_speed_at(r: &RideRoute, ride_idx: u32, j: u32, d: f64, ping_sec: f64) -> f64 {
    if d >= r.len {
        return 0.0;
    }
    // Red lights timed by ping, not distance (a distance-gated stop freezes d
    // and the car never leaves) — clears because j keeps advancing.
    let cycle = 40 + (30.0 * ride_hash01(ride_idx, 5)).floor() as u32;
    let red_len = 3 + (4.0 * ride_hash01(ride_idx, 6)).floor() as u32;
    if j % cycle < red_len && ride_hash01(ride_idx, 300 + j / cycle) < 0.5 {
        return 0.0;
    }
    let cruise = 34.0 + 20.0 * ride_hash01(ride_idx, 3);
    let ramp_up = ((j as f64 * ping_sec) / 8.0).min(1.0);
    let noise = 0.85 + 0.3 * ride_hash01(ride_idx, 1000 + j);
    cruise * ramp_up * noise
}

fn ride_base_epoch_sec(p: &GenParams) -> i64 {
    let d = if p.date_from.is_empty() {
        "2026-01-01"
    } else {
        p.date_from.as_str()
    };
    RIDE_EPOCH.with_borrow_mut(|slot| {
        if let Some((cached, epoch)) = slot.as_ref() {
            if cached == d {
                return *epoch;
            }
        }
        let epoch =
            chrono::NaiveDateTime::parse_from_str(&format!("{d} 08:00:00"), "%Y-%m-%d %H:%M:%S")
                .map(|dt| dt.and_utc().timestamp())
                .unwrap_or(0);
        *slot = Some((d.to_string(), epoch));
        epoch
    })
}

pub(super) fn ride_ping(row_idx: u64, p: &GenParams) -> RidePing {
    let pings = (p.ride_pings.unwrap_or(200.0).floor() as u64).max(2);
    let ping_sec = p.ping_sec.unwrap_or(2.0).max(1.0);
    let base = ride_base_epoch_sec(p);
    let ping_key = (row_idx, pings, ping_sec.to_bits(), base);
    if let Some((key, ping)) = RIDE_PING_CACHE.get() {
        if key == ping_key {
            return ping;
        }
    }
    let ride_idx = (row_idx / pings) as u32;
    let k = (row_idx % pings) as u32;
    let mps = |kmh: f64| kmh * 1000.0 / 3600.0;
    let ping = RIDE_ROUTE.with_borrow_mut(|slot| {
        if !matches!(slot, Some((i, _)) if *i == ride_idx) {
            *slot = Some((ride_idx, ride_route_for(ride_idx)));
        }
        let r = &slot.as_ref().unwrap().1;
        // Continue from the cached step when this ping succeeds it (the
        // generation loop's shape); re-simulate from 0 on any other access.
        let mut from_j = 0u32;
        let mut d = 0.0f64;
        if let Some(((ri, kk, pg, ps), dd)) = RIDE_D.get() {
            if ri == ride_idx && kk <= k && pg == pings && ps == ping_sec.to_bits() {
                from_j = kk;
                d = dd;
            }
        }
        for j in from_j..k {
            d += mps(ride_speed_at(r, ride_idx, j, d, ping_sec)) * ping_sec;
            if d >= r.len {
                d = r.len;
                break;
            }
        }
        RIDE_D.set(Some(((ride_idx, k, pings, ping_sec.to_bits()), d)));
        let speed = ride_speed_at(r, ride_idx, k, d, ping_sec);
        let (lat, lon, heading) = ride_at(r, d);
        let start = base + ride_idx as i64 * 180;
        RidePing {
            car_id:      ride_idx as i64 + 1,
            lat:         (lat * 1e6).round() / 1e6,
            lon:         (lon * 1e6).round() / 1e6,
            speed_kmh:   (speed * 10.0).round() / 10.0,
            heading_deg: heading.round() as i64,
            epoch_sec:   start + k as i64 * ping_sec as i64,
        }
    });
    RIDE_PING_CACHE.set(Some((ping_key, ping)));
    ping
}
