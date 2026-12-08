//! MusicXML (score-partwise) → [`Score`]. Written from the MusicXML 4.0 specification.
//! Unknown elements are ignored.

use std::collections::{BTreeMap, HashMap};

use scoreart_model::marks::{MARKS, XmlGroup};
use scoreart_model::{
    Anchor, Arpeggio, Articulation, Barline, BeatUnit, Clef, Duration, Dynamic, Event, EventKind, Grace,
    InstrumentChange, Jump, KeySig, MeasureInfo, Meta, Note, NoteHead, NoteValue, PageFormat, Part,
    PartMeasure, PartSound, Pitch, Placement, PlaybackStyle, Score, Spanner, SpannerKind, StaffMeasure, Step,
    TPQ, Tempo, TextSettings, TimeSig, TimeSymbol, Tremolo, Tuplet, Voice, clip, limits,
};

use crate::Error;

/// Placement of a moved text: the direction's `placement` and the element's
/// `relative-x`/`relative-y` (tenths, y up).
/// A staff text's `justify` and `valign` on its placement.
fn words_alignment(el: &Element, p: Placement) -> Placement {
    use scoreart_model::{HAlign, VAlign};
    let halign = match el.attr("justify").map(str::trim) {
        Some("center") => HAlign::Center,
        Some("right") => HAlign::Right,
        _ => HAlign::Left,
    };
    let valign = match el.attr("valign").map(str::trim) {
        Some("top") => VAlign::Top,
        Some("middle") => VAlign::Middle,
        Some("bottom") => VAlign::Bottom,
        _ => VAlign::Baseline,
    };
    Placement { halign, valign, ..p }
}

fn placement_attrs(direction: &Element, el: &Element) -> Option<Placement> {
    let below = direction.attr("placement") == Some("below");
    let num = |k: &str| {
        el.attr(k)
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
    };
    let (x, y) = (num("relative-x"), num("relative-y"));
    (below || x != 0.0 || y != 0.0).then(|| Placement::from_sp(x / 10.0, -y / 10.0, below))
}
use crate::dom::Element;

/// A line that starts or stops on a note.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Family {
    Slur,
    Gliss,
    Trill,
}

/// A note or rest as read, before it is placed into voices.
/// A staff and, when a direction names one, the voice its mark belongs to.
type Sv = (usize, Option<u32>);

struct Raw {
    staff: usize,
    voice: u32,
    onset: u64,
    ticks: u64,
    event: Event,
    starts: Vec<(Family, String, SpannerKind, i16)>,
    stops: Vec<(Family, String)>,
}

/// A line start or stop from a `<direction>` at a time position.
#[derive(Clone, Debug)]
enum DirMark {
    Start {
        key: String,
        kind: SpannerKind,
        dy: i16,
        spread: u8,
    },
    Stop {
        key: String,
        spread: u8,
    },
    /// A pedal released and pressed again at a note: one ends there, the next starts.
    Change {
        key: String,
        dy: i16,
    },
}

pub fn read(root: &Element) -> Result<Score, Error> {
    match root.name.as_str() {
        "score-partwise" => {}
        "score-timewise" => return Err(Error::Unsupported("score-timewise MusicXML".into())),
        other => return Err(Error::Unsupported(format!("root element <{other}>"))),
    }
    let mut score = Score {
        meta: read_meta(root),
        playback: read_playback(root),
        ..Score::default()
    };
    read_texts(root, &mut score);

    // Written by ScoreArt itself?
    let ours = root
        .path(&["identification", "encoding", "software"])
        .is_some_and(|e| e.text.trim().starts_with("ScoreArt"));
    // Part list: names and MIDI programs.
    let mut infos: Vec<(String, String, String, u8, PartSound)> = Vec::new();
    if let Some(list) = root.child("part-list") {
        for sp in list.children_named("score-part") {
            let id = sp.attr("id").unwrap_or_default().to_string();
            let name = sp.child_text("part-name").unwrap_or_default().to_string();
            let abbr = sp.child_text("part-abbreviation").unwrap_or_default().to_string();
            let program = sp
                .path(&["midi-instrument", "midi-program"])
                .and_then(|e| e.text.trim().parse::<i32>().ok())
                .map(|p| (p - 1).clamp(0, 127) as u8);
            // No program written, or piano for a part whose name clearly says otherwise (as
            // files without programs were saved): take it from the instrument's names.
            let inst = sp
                .path(&["score-instrument", "instrument-name"])
                .map(|e| e.text.as_str())
                .unwrap_or("");
            let guess = program_for_name(&name).or_else(|| program_for_name(inst));
            // A piano program is doubted only in files of other programs (some write it for
            // every part); ScoreArt writes the program it plays, whatever the part is called.
            let program = match (program, guess) {
                (None, Some(g)) => g,
                (Some(0), Some(g)) if !ours => g,
                (p, _) => p.unwrap_or(0),
            };
            let mut sound = PartSound::default();
            if let Some(v) = sp.path(&["score-instrument", "virtual-instrument"]) {
                sound.library = clip(v.child_text("virtual-library").unwrap_or_default().trim());
                sound.preset = clip(v.child_text("virtual-name").unwrap_or_default().trim());
            }
            if let Some(v) = sp
                .path(&["midi-instrument", "volume"])
                .and_then(|e| e.text.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite())
            {
                sound.volume = v.round().clamp(0.0, 100.0) as u8;
            }
            if let Some(v) = sp
                .path(&["midi-instrument", "pan"])
                .and_then(|e| e.text.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite())
            {
                // Degrees (-180…180, ±90 = hard left/right) → -100…100.
                let deg = if v.abs() > 90.0 { v.signum() * 180.0 - v } else { v };
                sound.pan = (deg / 0.9).round().clamp(-100.0, 100.0) as i8;
            }
            infos.push((id, name, abbr, program, sound));
        }
    }

    for (pi, part_el) in root.children_named("part").enumerate() {
        if pi >= limits::MAX_PARTS {
            break;
        }
        let id = part_el.attr("id").unwrap_or_default().to_string();
        let (name, abbr, program, sound) = infos
            .iter()
            .find(|i| i.0 == id)
            .map(|i| (i.1.clone(), i.2.clone(), i.3, i.4.clone()))
            .unwrap_or_else(|| (format!("Part {}", pi + 1), String::new(), 0, PartSound::default()));
        let mut part = read_part(&mut score, pi, part_el, id, name, abbr, program)?;
        part.sound = sound;
        score.parts.push(part);
    }
    if score.parts.is_empty() {
        return Err(Error::Invalid("no parts".into()));
    }
    // Other programs end with a final barline without writing one; ScoreArt writes it, so a
    // regular barline at the end of its own files was chosen.
    if !ours
        && let Some(last) = score.measures.last_mut()
        && last.barline == Barline::Regular
    {
        last.barline = Barline::Final;
    }
    if let Some(d) = root.child("defaults") {
        score.page = read_defaults(d);
    }
    read_layout(root, &mut score, ours);
    read_credits(root, &mut score);
    score.normalize();
    Ok(score)
}

fn misc_field<'a>(root: &'a Element, name: &str) -> Option<&'a str> {
    root.path(&["identification", "miscellaneous"])?
        .children_named("miscellaneous-field")
        .find(|f| f.attr("name") == Some(name))
        .map(|f| f.text.trim())
}

/// ScoreArt's own page settings, and — in a file ScoreArt laid out — which of the written
/// system and page starts are the user's breaks (the others only show ScoreArt's layout to
/// other programs).
/// An event as long as `ticks`: itself when its value says so; otherwise (a length no single
/// value has, like a maxima) tied notes or rests that add up to it. Tuplets keep their value
/// (other programs round their durations).
fn split_event(e: &Event, ticks: u64) -> Vec<Event> {
    let own = u64::from(e.ticks());
    // Only lengths on the grid of 64ths are split; odd ones (rounded tuplets) stay as written.
    if e.duration.tuplet.is_some()
        || own.abs_diff(ticks) < u64::from(TPQ / 64)
        || ticks == 0
        || !ticks.is_multiple_of(u64::from(TPQ / 16))
    {
        return vec![e.clone()];
    }
    let parts = Duration::decompose(ticks.min(u64::from(TPQ) * 512) as u32);
    let Some((first, rest)) = parts.split_first() else {
        return vec![e.clone()];
    };
    let mut out = Vec::with_capacity(parts.len());
    let mut head = e.clone();
    head.duration = *first;
    out.push(head);
    for d in rest {
        out.push(match &e.kind {
            EventKind::Chord(notes) => Event::chord(notes.clone(), *d),
            EventKind::Rest => Event::rest(*d),
        });
    }
    // Every piece but the last is tied on; the last keeps the note's own ties.
    let n = out.len();
    for (i, piece) in out.iter_mut().enumerate() {
        if let EventKind::Chord(notes) = &mut piece.kind {
            for (k, note) in notes.iter_mut().enumerate() {
                note.tie = if i + 1 < n {
                    true
                } else {
                    e.notes().get(k).is_some_and(|x| x.tie)
                };
            }
        }
    }
    out
}

/// A `<time>`: beats and beat type. Composite signatures ("3+2" beats, or several
/// beats/beat-type pairs like 3/8 + 2/8 + 3/4) become one signature of the same length over
/// the smallest beat (3/8 + 2/8 + 3/4 → 11/8).
fn time_of(ts: &Element) -> (i64, i64) {
    let beats: Vec<i64> = ts
        .children_named("beats")
        .map(|b| {
            b.text
                .split('+')
                .map(|x| x.trim().parse::<i64>().ok())
                .sum::<Option<i64>>()
                .unwrap_or(4)
        })
        .collect();
    let types: Vec<i64> = ts
        .children_named("beat-type")
        .map(|b| b.text.trim().parse::<i64>().unwrap_or(4))
        .collect();
    if beats.len() <= 1 {
        return (
            beats.first().copied().unwrap_or(4),
            types.first().copied().unwrap_or(4),
        );
    }
    let unit = types
        .iter()
        .copied()
        .filter(|t| *t > 0 && *t <= 64)
        .max()
        .unwrap_or(4);
    // (A sum beyond what a signature holds keeps the first part; the measure grows to fit.)
    let total = beats
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let t = types
                .get(i)
                .or(types.last())
                .copied()
                .filter(|t| *t > 0)
                .unwrap_or(4);
            b.saturating_mul(unit / t.min(unit))
        })
        .sum();
    (total, unit)
}

fn read_layout(root: &Element, score: &mut Score, ours: bool) {
    if let Some(page) =
        misc_field(root, "scoreart-page").and_then(|j| serde_json::from_str::<PageFormat>(j).ok())
    {
        score.page = page.clamped();
    }
    if let Some(c) = misc_field(root, "scoreart-created") {
        score.meta.created = clip(c);
    }
    let json = |name: &str| -> Vec<serde_json::Value> {
        misc_field(root, name)
            .and_then(|j| serde_json::from_str::<Vec<serde_json::Value>>(j).ok())
            .unwrap_or_default()
    };
    let sections = json("scoreart-sections");
    let n = |v: &serde_json::Value, k: &str| v.get(k).and_then(serde_json::Value::as_u64).map(|x| x as usize);
    let f = |v: &serde_json::Value, k: &str| v.get(k).and_then(serde_json::Value::as_f64).map(|x| x as f32);
    let b = |v: &serde_json::Value, k: &str| v.get(k).and_then(serde_json::Value::as_bool);
    for v in &sections {
        if let Some(info) = n(v, "measure").and_then(|m| score.measures.get_mut(m)) {
            let d = scoreart_model::SectionBreak::default();
            info.section = Some(scoreart_model::SectionBreak {
                pause: f(v, "pause").unwrap_or(d.pause),
                long_names: b(v, "long_names").unwrap_or(d.long_names),
                restart_numbers: b(v, "restart_numbers").unwrap_or(d.restart_numbers),
            });
            info.system_break = false;
        }
    }
    for v in json("scoreart-spacers") {
        if let (Some(p), Some(s), Some(m)) = (n(&v, "part"), n(&v, "staff"), n(&v, "measure"))
            && let Some(sm) = score
                .parts
                .get_mut(p)
                .and_then(|pt| pt.measures.get_mut(m))
                .and_then(|pm| pm.staves.get_mut(s))
        {
            sm.spacer_up = f(&v, "up");
            sm.spacer_down = f(&v, "down");
            sm.spacer_fixed = f(&v, "fixed");
        }
    }
    for v in json("scoreart-hidden") {
        if let Some(info) = n(&v, "tempo").and_then(|m| score.measures.get_mut(m)) {
            info.tempo_hidden = true;
        }
        // Staff texts that take no room.
        let free: Vec<usize> = v
            .get("free")
            .and_then(|d| d.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_u64()).map(|x| x as usize).collect())
            .unwrap_or_default();
        if let [p, s, vi, m, ei] = free[..]
            && let Some(pl) = score
                .voice_mut(p, s, m, vi)
                .and_then(|v| v.events.get_mut(ei))
                .and_then(|e| e.text_place.as_mut())
        {
            pl.free = true;
        }
        let at: Vec<usize> = v
            .get("dynamic")
            .and_then(|d| d.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_u64()).map(|x| x as usize).collect())
            .unwrap_or_default();
        if let [p, s, vi, m, ei] = at[..]
            && let Some(e) = score.voice_mut(p, s, m, vi).and_then(|v| v.events.get_mut(ei))
        {
            e.dynamic_hidden = true;
        }
    }
    for v in json("scoreart-parts") {
        if let Some(p) = n(&v, "part").and_then(|p| score.parts.get_mut(p)) {
            if let Some(h) = v.get("hide_empty").and_then(|h| h.as_array()) {
                p.hide_empty = h.iter().take(64).map(|x| x.as_bool().unwrap_or(false)).collect();
            }
            for c in v
                .get("change_abbreviations")
                .and_then(|c| c.as_array())
                .into_iter()
                .flatten()
            {
                if let (Some(m), Some(a)) = (
                    c.get(0).and_then(|m| m.as_u64()),
                    c.get(1).and_then(|a| a.as_str()),
                ) && let Some(ch) = p
                    .measures
                    .get_mut(m as usize)
                    .and_then(|pm| pm.instrument_change.as_mut())
                {
                    ch.abbreviation = clip(a);
                }
            }
            if let Some(h) = v.get("harmony") {
                let d = scoreart_model::HarmonySound::default();
                p.harmony = scoreart_model::HarmonySound {
                    play: b(h, "play").unwrap_or(d.play),
                    program: n(h, "program").map_or(d.program, |x| x.min(127) as u8),
                    volume: n(h, "volume").map_or(d.volume, |x| x.min(100) as u8),
                };
            }
        }
    }
    if !ours {
        // Another program numbering a measure 1 again after counted ones: a new section.
        if let Some(part) = root.children_named("part").next() {
            let mut prev: Option<u64> = None;
            for (mi, m) in part.children_named("measure").enumerate() {
                let num = m.attr("number").and_then(|v| v.trim().parse::<u64>().ok());
                if num == Some(1)
                    && prev.is_some_and(|p| p > 1)
                    && let Some(info) = mi.checked_sub(1).and_then(|i| score.measures.get_mut(i))
                {
                    info.section = Some(scoreart_model::SectionBreak {
                        pause: 0.0,
                        ..scoreart_model::SectionBreak::default()
                    });
                    info.system_break = false;
                }
                if num.is_some() {
                    prev = num;
                }
            }
        }
        return;
    }
    let Some(j) =
        misc_field(root, "scoreart-breaks").and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
    else {
        return;
    };
    let list = |k: &str| -> Vec<usize> {
        j.get(k)
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_u64()).map(|v| v as usize).collect())
            .unwrap_or_default()
    };
    let (lines, pages) = (list("line"), list("page"));
    for (m, info) in score.measures.iter_mut().enumerate() {
        info.system_break = lines.contains(&m);
        info.page_break = pages.contains(&m);
    }
    // Empty frames: [measure, height].
    for f in j.get("frames").and_then(|v| v.as_array()).into_iter().flatten() {
        let m = f.get(0).and_then(|v| v.as_u64()).map(|v| v as usize);
        let h = f.get(1).and_then(|v| v.as_f64()).filter(|h| h.is_finite());
        if let (Some(m), Some(h)) = (m, h)
            && let Some(info) = score.measures.get_mut(m)
        {
            info.frame_after = Some(h.clamp(0.0, 200.0) as f32);
        }
    }
}

/// The title page's texts from the credits of page 1 (as MuseScore writes them): what the
/// work and creator elements did not give, and the font sizes as text styles. More title
/// credits (titles of further pieces in the file) become headings above the system they stand
/// over.
fn read_credits(root: &Element, score: &mut Score) {
    use scoreart_model::TextKind;
    let defaults = root.child("defaults");
    let page_h = defaults
        .and_then(|d| d.path(&["page-layout", "page-height"]))
        .and_then(|e| e.text.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0);
    let top_margin = defaults
        .and_then(|d| d.child("page-layout"))
        .and_then(|p| {
            p.children_named("page-margins")
                .find(|m| m.attr("type") != Some("even"))
        })
        .and_then(|m| m.child_num("top-margin"))
        .unwrap_or(0.0);
    let mut credits: Vec<(usize, String, String, f64, String, Option<f64>)> = Vec::new();
    for c in root.children_named("credit") {
        let page = c.attr("page").and_then(|p| p.parse::<usize>().ok()).unwrap_or(1);
        let ty = c.child_text("credit-type").unwrap_or_default().trim().to_string();
        for w in c.children_named("credit-words") {
            let text = clip(w.text.trim());
            if text.is_empty() {
                continue;
            }
            let y = w
                .attr("default-y")
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.0);
            let justify = w.attr("justify").unwrap_or("").to_string();
            let size = w
                .attr("font-size")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v > 0.0);
            credits.push((page, ty.clone(), text, y, justify, size));
        }
    }
    if credits.is_empty() {
        return;
    }
    // Credits without a type: guess from where they stand (MusicXML 3 files).
    let guess = |ty: &str, y: f64, justify: &str| -> String {
        if !ty.is_empty() {
            return ty.to_string();
        }
        match (page_h, justify) {
            (Some(h), _) if y < h * 0.15 => "rights".into(),
            (_, "right") => "composer".into(),
            (_, "left") => "lyricist".into(),
            _ => "title".into(),
        }
    };
    let mut titles = 0usize;
    let mut extra: Vec<(usize, f64, String)> = Vec::new();
    // Highest first on each page.
    credits.sort_by(|a, b| a.0.cmp(&b.0).then(b.3.total_cmp(&a.3)));
    for (page, ty, text, y, justify, size) in credits {
        let ty = guess(&ty, y, &justify);
        let (kind, slot) = match ty.as_str() {
            "title" if page == 1 && titles == 0 => (TextKind::Title, Some(&mut score.meta.title)),
            "title"
                if page == 1
                    && titles == 1
                    && score.meta.subtitle.is_empty()
                    && size.is_some_and(|s| s < 18.0) =>
            {
                (TextKind::Subtitle, Some(&mut score.meta.subtitle))
            }
            "title" => {
                extra.push((page, y, text));
                continue;
            }
            "subtitle" => (TextKind::Subtitle, Some(&mut score.meta.subtitle)),
            "composer" | "arranger" => (TextKind::Composer, Some(&mut score.meta.composer)),
            "lyricist" | "poet" => (TextKind::Lyricist, Some(&mut score.meta.lyricist)),
            "rights" => (TextKind::Copyright, Some(&mut score.meta.copyright)),
            _ => continue,
        };
        if kind == TextKind::Title || (kind == TextKind::Subtitle && titles == 1) {
            titles += 1;
        }
        if let Some(slot) = slot
            && slot.is_empty()
        {
            *slot = text;
        }
        if let Some(sz) = size {
            let mut st = score.text_styles.get(kind);
            st.size = ((sz.clamp(4.0, 96.0) * 2.0).round() / 2.0) as f32;
            score.text_styles.set(kind, st);
        }
    }
    if extra.is_empty() {
        return;
    }
    // Where the systems stand: from the print elements of the first part (tenths below the
    // top margin of their page).
    let Some(part) = root.children_named("part").next() else {
        return;
    };
    let staff_count: f64 = score
        .parts
        .iter()
        .map(|p| p.staff_count() as f64)
        .sum::<f64>()
        .max(1.0);
    let staff_dist = defaults
        .and_then(|d| d.path(&["staff-layout", "staff-distance"]))
        .and_then(|e| e.text.trim().parse::<f64>().ok())
        .unwrap_or(65.0);
    let sys_height = staff_count * 40.0 + (staff_count - 1.0) * staff_dist;
    let mut systems: Vec<(usize, usize, f64)> = Vec::new(); // (page, first measure, top)
    let (mut page, mut top) = (1usize, 0.0f64);
    for (mi, m) in part.children_named("measure").enumerate() {
        let Some(p) = m.child("print") else {
            if mi == 0 {
                systems.push((1, 0, 0.0));
            }
            continue;
        };
        let new_page = p.attr("new-page") == Some("yes");
        let new_system = new_page || p.attr("new-system") == Some("yes") || mi == 0;
        if !new_system {
            continue;
        }
        let num = |k: &str| {
            p.path(&["system-layout", k])
                .and_then(|e| e.text.trim().parse::<f64>().ok())
        };
        if new_page {
            page += 1;
        }
        top = match (
            mi == 0 || new_page,
            num("top-system-distance"),
            num("system-distance"),
        ) {
            (true, Some(t), _) => t,
            (true, None, _) => 0.0,
            (false, _, d) => top + sys_height + d.unwrap_or(100.0),
        };
        systems.push((page, mi, top));
    }
    let n = score.measures.len();
    for (pg, y, text) in extra {
        let from_top = page_h.map_or(0.0, |h| h - y - top_margin);
        let measure = systems
            .iter()
            .find(|(p, _, t)| *p == pg && *t > from_top)
            .or_else(|| systems.iter().find(|(p, ..)| *p > pg))
            .map_or(n, |s| s.1);
        if score.blocks.len() < scoreart_model::limits::MAX_BLOCKS {
            score
                .blocks
                .push(scoreart_model::TextBlock::new(TextKind::Heading, text, measure));
        }
    }
}

/// Page size, margins and distances from `<defaults>` (lengths in tenths of a staff space).
fn read_defaults(d: &Element) -> PageFormat {
    let mut f = PageFormat::default();
    if let Some(s) = d.child("scaling")
        && let (Some(mm), Some(tenths)) = (s.child_num("millimeters"), s.child_num("tenths"))
        && mm > 0.0
        && tenths > 0.0
    {
        f.staff_space_mm = (mm / tenths * 10.0) as f32;
    }
    let mm = |tenths: f64| (tenths / 10.0) as f32 * f.staff_space_mm;
    if let Some(p) = d.child("page-layout") {
        if let Some(w) = p.child_num("page-width") {
            f.width_mm = mm(w);
        }
        if let Some(h) = p.child_num("page-height") {
            f.height_mm = mm(h);
        }
        // Odd (or both) pages' margins, and the even pages' when they differ (two-sided).
        let read = |m: &Element| -> [Option<f32>; 4] {
            ["top-margin", "bottom-margin", "left-margin", "right-margin"].map(|k| m.child_num(k).map(&mm))
        };
        let odd = p
            .children_named("page-margins")
            .find(|m| m.attr("type") != Some("even"))
            .map(read);
        let even = p
            .children_named("page-margins")
            .find(|m| m.attr("type") == Some("even"))
            .map(read);
        if let Some([t, b, l, r]) = odd.or(even) {
            for (v, slot) in [
                (t, &mut f.margin_top_mm),
                (b, &mut f.margin_bottom_mm),
                (l, &mut f.margin_left_mm),
                (r, &mut f.margin_right_mm),
            ] {
                if let Some(v) = v {
                    *slot = v;
                }
            }
        }
        let [t, b, l, r] = f.margins_mm(1);
        let [et, eb, el, er] = even.unwrap_or([None; 4]);
        (
            f.even_margin_top_mm,
            f.even_margin_bottom_mm,
            f.even_margin_left_mm,
            f.even_margin_right_mm,
        ) = (et.unwrap_or(t), eb.unwrap_or(b), el.unwrap_or(l), er.unwrap_or(r));
        let differ = |a: f32, b: f32| (a - b).abs() > 0.05;
        f.two_sided = differ(f.even_margin_top_mm, t)
            || differ(f.even_margin_bottom_mm, b)
            || differ(f.even_margin_left_mm, l)
            || differ(f.even_margin_right_mm, r);
    }
    if let Some(v) = d
        .path(&["system-layout", "system-distance"])
        .and_then(|e| e.text.trim().parse::<f32>().ok())
    {
        f.system_gap = v / 10.0;
    }
    if let Some(v) = d
        .path(&["staff-layout", "staff-distance"])
        .and_then(|e| e.text.trim().parse::<f32>().ok())
    {
        f.staff_gap = v / 10.0;
    }
    if let Some(a) = d.child("appearance") {
        for o in a.children_named("other-appearance") {
            let v = o.text.trim().parse::<f32>().ok();
            match (o.attr("type"), v) {
                (Some("scoreart-part-distance"), Some(v)) => f.part_gap = v / 10.0,
                (Some("scoreart-note-spacing"), Some(v)) => f.spacing = v,
                _ => {}
            }
        }
    }
    // Undo the rounding of the written tenths (15 mm stays 15 mm).
    let r = |v: &mut f32| *v = (*v * 1000.0).round() / 1000.0;
    for v in [
        &mut f.width_mm,
        &mut f.height_mm,
        &mut f.margin_top_mm,
        &mut f.margin_bottom_mm,
        &mut f.margin_left_mm,
        &mut f.margin_right_mm,
        &mut f.even_margin_top_mm,
        &mut f.even_margin_bottom_mm,
        &mut f.even_margin_left_mm,
        &mut f.even_margin_right_mm,
        &mut f.staff_space_mm,
        &mut f.staff_gap,
        &mut f.part_gap,
        &mut f.system_gap,
        &mut f.spacing,
    ] {
        r(v);
    }
    f.clamped()
}

/// The General MIDI program for an instrument name (English or German), if it is clear.
pub fn program_for_name(name: &str) -> Option<u8> {
    let n = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    Some(
        if has(&[
            "kontrabass",
            "contrabass",
            "double bass",
            "basses",
            "bässe",
            "string bass",
        ]) {
            43
        } else if has(&["violoncell", "cello"]) {
            42
        } else if has(&["viola", "bratsche"]) {
            41
        } else if has(&["violin", "violine", "geige"]) {
            40
        } else if has(&["harp", "harfe"]) {
            46
        } else if has(&["timpani", "pauke"]) {
            47
        } else if has(&["piccolo"]) {
            72
        } else if has(&["flute", "flöte", "floete"]) {
            73
        } else if has(&["oboe", "english horn", "cor anglais", "englischhorn"]) {
            68
        } else if has(&["clarinet", "klarinette"]) {
            71
        } else if has(&["bassoon", "fagott"]) {
            70
        } else if has(&["sax"]) {
            65
        } else if has(&["trumpet", "trompete", "cornet", "kornett"]) {
            56
        } else if has(&["trombone", "posaune"]) {
            57
        } else if has(&["tuba"]) {
            58
        } else if has(&["horn"]) {
            60
        } else if has(&[
            "choir", "chor", "soprano", "sopran", "alto", "alt ", "tenor", "baritone", "bariton", "voice",
            "stimme", "gesang",
        ]) {
            52
        } else if has(&["organ", "orgel"]) {
            19
        } else if has(&["guitar", "gitarre"]) {
            24
        } else if has(&["strings", "streicher"]) {
            48
        } else if has(&["piano", "klavier", "flügel"]) {
            0
        } else {
            return None;
        },
    )
}

/// A wedge's opening (`spread`, tenths), 0 when none is written.
fn wedge_spread(el: &Element) -> u8 {
    el.attr("spread")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .map_or(0, |v| v.round().clamp(1.0, 255.0) as u8)
}

/// How far a line was moved: `relative-y` (tenths, up) → tenths of a staff space, down.
fn line_dy(el: &Element) -> i16 {
    el.attr("relative-y")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .map_or(0, |v| (-v).round().clamp(-2000.0, 2000.0) as i16)
}

/// ScoreArt's playback settings, kept as miscellaneous fields.
fn read_playback(root: &Element) -> PlaybackStyle {
    let mut p = PlaybackStyle::default();
    if let Some(misc) = root.path(&["identification", "miscellaneous"]) {
        for f in misc.children_named("miscellaneous-field") {
            match f.attr("name") {
                Some("scoreart-reverb") => {
                    if let Ok(v) = f.text.trim().parse::<u8>() {
                        p.reverb = v.min(100);
                    }
                }
                Some("scoreart-humanize") => p.humanize = f.text.trim() != "no",
                Some("scoreart-optimize") => p.optimize = f.text.trim() != "no",
                _ => {}
            }
        }
    }
    p
}

/// ScoreArt's text styles and blocks, kept as one miscellaneous field.
fn read_texts(root: &Element, score: &mut Score) {
    let Some(misc) = root.path(&["identification", "miscellaneous"]) else {
        return;
    };
    for f in misc.children_named("miscellaneous-field") {
        if f.attr("name") == Some("scoreart-text")
            && let Ok(t) = serde_json::from_str::<TextSettings>(f.text.trim())
        {
            t.apply(score);
        }
    }
}

fn read_meta(root: &Element) -> Meta {
    let mut m = Meta::default();
    if let Some(t) = root.path(&["work", "work-title"]) {
        m.title = clip(t.text.trim());
    }
    if let Some(t) = root.child_text("movement-title") {
        if m.title.is_empty() {
            m.title = clip(t);
        } else {
            m.subtitle = clip(t);
        }
    }
    if let Some(id) = root.child("identification") {
        for c in id.children_named("creator") {
            match c.attr("type") {
                Some("composer") => m.composer = clip(c.text.trim()),
                Some("lyricist") | Some("poet") => m.lyricist = clip(c.text.trim()),
                _ => {}
            }
        }
        if let Some(r) = id.child_text("rights") {
            m.copyright = clip(r);
        }
    }
    m
}

fn clef_of(el: &Element) -> Clef {
    let sign = el.child_text("sign").unwrap_or("G");
    let line = el.child_num("line").unwrap_or(0.0) as i32;
    let oct = el.child_num("clef-octave-change").unwrap_or(0.0) as i32;
    match (sign, line) {
        ("G", _) if oct < 0 => Clef::Treble8vb,
        ("G", _) => Clef::Treble,
        ("F", _) => Clef::Bass,
        ("C", 4) => Clef::Tenor,
        ("C", _) => Clef::Alto,
        ("percussion", _) => Clef::Percussion,
        _ => Clef::Treble,
    }
}

/// The catalogue mark for a MusicXML element in a notations group.
fn mark_for(group: XmlGroup, el: &Element) -> Option<Articulation> {
    let name = el.name.as_str();
    let text = el.text.trim();
    let candidates = MARKS.iter().filter(|d| d.xml == group);
    // Fermatas: the shape is the element's text.
    if group == XmlGroup::Fermata {
        let shape = if text.is_empty() { "normal" } else { text };
        return MARKS
            .iter()
            .find(|d| d.xml == XmlGroup::Fermata && d.xml_name == shape)
            .or_else(|| MARKS.iter().find(|d| d.id == "fermata"))
            .and_then(|d| Articulation::from_id(d.id));
    }
    // A SMuFL name wins (other-* elements, special variants).
    if let Some(smufl) = el.attr("smufl")
        && let Some(d) = MARKS
            .iter()
            .find(|d| d.glyph_above == smufl || d.glyph_below == smufl)
    {
        return Articulation::from_id(d.id);
    }
    let mut best = None;
    for d in candidates.filter(|d| d.xml_name == name) {
        match d.xml_attr {
            Some(("smufl", _)) => {}
            Some((k, v)) => {
                let actual = if k == "value" { Some(text) } else { el.attr(k) };
                if actual == Some(v) {
                    return Articulation::from_id(d.id);
                }
            }
            None => best = best.or(Some(d)),
        }
    }
    best.and_then(|d| Articulation::from_id(d.id))
}

fn parse_pitch(p: &Element, step_tag: &str, oct_tag: &str) -> Pitch {
    let step = p
        .child_text(step_tag)
        .and_then(|s| s.chars().next())
        .and_then(Step::from_letter)
        .unwrap_or(Step::C);
    let alter = p.child_num("alter").unwrap_or(0.0).round() as i8;
    let octave = p.child_num(oct_tag).unwrap_or(4.0) as i32;
    Pitch::new(step, alter, octave)
}

/// Chord-symbol text from a `<harmony>` element.
fn harmony_text(h: &Element) -> Option<String> {
    let root = h.child("root")?;
    let step = root.child_text("root-step")?.chars().next()?;
    let alter = match root.child_num("root-alter").map(|a| a.round() as i32) {
        Some(1) => "#",
        Some(-1) => "b",
        _ => "",
    };
    let kind_el = h.child("kind");
    let suffix = kind_el
        .and_then(|k| k.attr("text").map(str::to_string))
        .or_else(|| {
            kind_el.map(|k| {
                match k.text.trim() {
                    "major" | "" => "",
                    "minor" => "m",
                    "dominant" => "7",
                    "major-seventh" => "maj7",
                    "minor-seventh" => "m7",
                    "diminished" => "dim",
                    "diminished-seventh" => "dim7",
                    "augmented" => "+",
                    "half-diminished" => "m7b5",
                    "suspended-fourth" => "sus4",
                    "suspended-second" => "sus2",
                    "major-sixth" => "6",
                    "minor-sixth" => "m6",
                    "dominant-ninth" => "9",
                    "power" => "5",
                    _ => "",
                }
                .to_string()
            })
        })
        .unwrap_or_default();
    let bass = h
        .child("bass")
        .and_then(|b| {
            let s = b.child_text("bass-step")?.chars().next()?;
            let a = match b.child_num("bass-alter").map(|a| a.round() as i32) {
                Some(1) => "#",
                Some(-1) => "b",
                _ => "",
            };
            Some(format!("/{s}{a}"))
        })
        .unwrap_or_default();
    Some(clip(&format!("{step}{alter}{suffix}{bass}")))
}

fn jump_from_words(w: &str) -> Option<Jump> {
    let t = w.trim().trim_end_matches('.').to_ascii_lowercase();
    Some(match t.as_str() {
        "fine" => Jump::Fine,
        "to coda" => Jump::ToCoda,
        "d.c" | "da capo" => Jump::DaCapo,
        "d.c. al fine" | "da capo al fine" => Jump::DaCapoAlFine,
        "d.c. al coda" | "da capo al coda" => Jump::DaCapoAlCoda,
        "d.s" | "dal segno" => Jump::DalSegno,
        "d.s. al fine" | "dal segno al fine" => Jump::DalSegnoAlFine,
        "d.s. al coda" | "dal segno al coda" => Jump::DalSegnoAlCoda,
        _ => return None,
    })
}

fn read_part(
    score: &mut Score,
    pi: usize,
    part_el: &Element,
    id: String,
    name: String,
    abbreviation: String,
    program: u8,
) -> Result<Part, Error> {
    let first_part = pi == 0;
    let mut divisions: u64 = 1;
    let mut staves: usize = 1;
    let mut hidden: Vec<bool> = Vec::new();
    let mut small: Vec<bool> = Vec::new();
    // A transposing instrument: how it sounds against what is written.
    let mut transpose = scoreart_model::Transposition::NONE;
    let mut clefs: BTreeMap<usize, Clef> = BTreeMap::new();
    let mut measures: Vec<PartMeasure> = Vec::new();
    // Open lines: (staff, voice, family, number) for note lines; (staff, key) for directions.
    let mut open_note: HashMap<(usize, usize, Family, String), (SpannerKind, Anchor, i16)> = HashMap::new();
    let mut open_dir: HashMap<(usize, String), (SpannerKind, usize, Anchor, i16, u8)> = HashMap::new();
    let mut open_ending: Option<(u8, usize)> = None;
    let mut ending_label: Option<String> = None;
    let mut repeat_staves: Vec<bool> = vec![false; limits::MAX_STAVES];

    for (mi, m_el) in part_el.children_named("measure").enumerate() {
        if mi >= limits::MAX_MEASURES {
            break;
        }
        if score.measures.len() <= mi {
            score.measures.push(MeasureInfo::default());
        }
        let mut raws: Vec<Raw> = Vec::new();
        let mut clef_changes: BTreeMap<usize, Clef> = BTreeMap::new();
        // Marks waiting for their note: ((staff, the voice the direction names), time, …).
        let mut pending_dyn: Vec<(Sv, u64, Dynamic, Option<Placement>)> = Vec::new();
        let mut pending_text: Vec<(Sv, u64, String, bool)> = Vec::new(); // (staff and voice, t, text, is_chord_symbol)
        let mut instrument_change: Option<InstrumentChange> = None;
        // Moved staff texts: (staff, time, placement).
        let mut pending_place: Vec<(Sv, u64, Placement)> = Vec::new();
        let mut pending_size: Vec<(Sv, u64, u8)> = Vec::new();
        let mut pending_chord_place: Vec<(Sv, u64, Placement)> = Vec::new();
        let mut dir_marks: Vec<(Sv, u64, DirMark)> = Vec::new();
        let mut graces: HashMap<(usize, u32), Vec<Grace>> = HashMap::new();
        let mut t: u64 = 0;
        let mut last_onset: u64 = 0;
        // How far the measure reaches with what takes time but is no event (forward, notes
        // that are not printed).
        let mut reach: u64 = 0;

        for c in &m_el.children {
            match c.name.as_str() {
                "print" => {
                    // <print new-system/new-page> starts this measure on a new line or page.
                    if first_part
                        && mi > 0
                        && let Some(prev) = score.measures.get_mut(mi - 1)
                    {
                        if c.attr("new-page") == Some("yes") {
                            prev.page_break = true;
                        } else if c.attr("new-system") == Some("yes") {
                            prev.system_break = true;
                        }
                    }
                }
                "attributes" => {
                    if let Some(t) = c.child("transpose") {
                        let n = |k: &str| t.child_num(k).filter(|v| v.is_finite()).unwrap_or(0.0);
                        // An octave change counts as twelve semitones and seven steps.
                        let oct = n("octave-change");
                        transpose = scoreart_model::Transposition::new(
                            (n("chromatic") + 12.0 * oct).clamp(-48.0, 48.0) as i8,
                            (n("diatonic") + 7.0 * oct).clamp(-28.0, 28.0) as i8,
                        );
                    }
                    if let Some(d) = c.child_num("divisions") {
                        divisions = (d as u64).clamp(1, 1_000_000);
                    }
                    if let Some(s) = c.child_num("staves") {
                        staves = (s as usize).clamp(1, limits::MAX_STAVES);
                    }
                    // Staves that are not printed.
                    for sd in c.children_named("staff-details") {
                        let n = sd
                            .attr("number")
                            .and_then(|n| n.parse::<usize>().ok())
                            .unwrap_or(1)
                            .clamp(1, limits::MAX_STAVES);
                        // A staff drawn smaller (cue size).
                        if sd.child_num("staff-size").is_some_and(|v| v < 90.0) {
                            if small.len() < n {
                                small.resize(n, false);
                            }
                            if let Some(h) = small.get_mut(n - 1) {
                                *h = true;
                            }
                        }
                        if sd.attr("print-object") == Some("no") {
                            if hidden.len() < n {
                                hidden.resize(n, false);
                            }
                            if let Some(h) = hidden.get_mut(n - 1) {
                                *h = true;
                            }
                        }
                    }
                    if first_part {
                        let info = score
                            .measures
                            .get_mut(mi)
                            .ok_or(Error::Invalid("measure".into()))?;
                        if let Some(k) = c.child("key")
                            && let Some(f) = k.child_num("fifths")
                        {
                            // The score's key sounds; a transposing part writes its own.
                            let inverse = scoreart_model::Transposition::new(
                                transpose.chromatic.saturating_neg(),
                                transpose.diatonic.saturating_neg(),
                            );
                            info.key = Some(inverse.written_key(KeySig::new(f as i32)));
                        }
                        if let Some(ts) = c.child("time") {
                            let (beats, bt) = time_of(ts);
                            if let Ok(mut sig) = TimeSig::new(beats, bt) {
                                sig.symbol = match ts.attr("symbol") {
                                    Some("common") => TimeSymbol::Common,
                                    Some("cut") => TimeSymbol::Cut,
                                    _ => TimeSymbol::Normal,
                                };
                                info.time = Some(sig);
                            }
                        }
                    }
                    for cl in c.children_named("clef") {
                        let n = cl
                            .attr("number")
                            .and_then(|n| n.parse::<usize>().ok())
                            .unwrap_or(1)
                            .max(1)
                            - 1;
                        if n < limits::MAX_STAVES {
                            if mi == 0 && t == 0 {
                                clefs.insert(n, clef_of(cl));
                            } else {
                                clef_changes.insert(n, clef_of(cl));
                            }
                        }
                    }
                    for ms in c.children_named("measure-style") {
                        if let Some(r) = ms.child("measure-repeat") {
                            let on = r.attr("type") == Some("start");
                            match ms.attr("number").and_then(|n| n.parse::<usize>().ok()) {
                                Some(n) if n >= 1 => {
                                    if let Some(x) = repeat_staves.get_mut(n - 1) {
                                        *x = on;
                                    }
                                }
                                _ => repeat_staves.iter_mut().for_each(|x| *x = on),
                            }
                        }
                    }
                }
                "note" => {
                    // Cue notes and notes that are not printed (other programs add them for
                    // playback, e.g. a written-out trill) take their time but show nothing.
                    if c.has("cue") || c.attr("print-object") == Some("no") && !c.has("rest") {
                        if !c.has("chord") && !c.has("grace") {
                            let d = c.child_num("duration").unwrap_or(0.0).max(0.0) as u64;
                            t = t.saturating_add(d.saturating_mul(u64::from(TPQ)) / divisions);
                            reach = reach.max(t);
                        }
                        continue;
                    }
                    let staff = c
                        .child_num("staff")
                        .map(|s| (s as usize).max(1) - 1)
                        .unwrap_or(0)
                        .min(limits::MAX_STAVES - 1);
                    let voice = c.child_num("voice").map(|v| v as u32).unwrap_or(1);
                    let pitch = c
                        .child("pitch")
                        .map(|p| parse_pitch(p, "step", "octave"))
                        .or_else(|| {
                            c.child("unpitched")
                                .map(|p| parse_pitch(p, "display-step", "display-octave"))
                        });
                    // Grace notes wait for the next real note of their voice.
                    if let Some(g) = c.child("grace") {
                        let list = graces.entry((staff, voice)).or_default();
                        if let Some(p) = pitch {
                            if c.has("chord")
                                && let Some(last) = list.last_mut()
                            {
                                if last.pitches.len() < limits::MAX_CHORD_NOTES {
                                    last.pitches.push(p);
                                }
                            } else if list.len() < limits::MAX_GRACE {
                                let value = c
                                    .child_text("type")
                                    .and_then(NoteValue::from_xml_name)
                                    .unwrap_or(NoteValue::Eighth);
                                list.push(Grace {
                                    pitches: vec![p],
                                    value,
                                    slash: g.attr("slash") == Some("yes"),
                                    // Taking time from the note before: a grace after that note.
                                    after: g.attr("steal-time-previous").is_some(),
                                });
                            }
                        }
                        continue;
                    }
                    let dur = c.child_num("duration").unwrap_or(0.0).max(0.0) as u64;
                    let ticks = dur.saturating_mul(u64::from(TPQ)) / divisions;
                    let is_chord = c.has("chord");
                    let onset = if is_chord { last_onset } else { t };
                    let note = pitch.map(|p| {
                        let mut n = Note::new(p);
                        n.tie = c.children_named("tie").any(|t| t.attr("type") == Some("start"))
                            || c.children_named("notations")
                                .any(|no| no.children_named("tied").any(|t| t.attr("type") == Some("start")));
                        if let Some(h) = c.child("notehead") {
                            n.head = NoteHead::from_id(h.text.trim()).unwrap_or_default();
                            n.paren = h.attr("parentheses") == Some("yes");
                        }
                        if let Some(a) = c.child("accidental")
                            && (a.attr("cautionary") == Some("yes")
                                || a.attr("parentheses") == Some("yes")
                                || a.attr("editorial") == Some("yes"))
                        {
                            n.forced = Some(scoreart_model::Accidental::from_alter(p.alter));
                        }
                        for no in c.children_named("notations") {
                            if let Some(f) = no.path(&["technical", "fingering"]) {
                                let txt = f.text.trim();
                                if !txt.is_empty() {
                                    n.fingering = Some(clip(txt));
                                }
                            }
                        }
                        n
                    });
                    // Marks and lines on this note (also read on chord notes; duplicates are ignored).
                    let mut marks: Vec<Articulation> = Vec::new();
                    let mut tremolo = Tremolo::None;
                    let mut arpeggio = Arpeggio::None;
                    let mut starts = Vec::new();
                    let mut stops = Vec::new();
                    for no in c.children_named("notations") {
                        for ch in &no.children {
                            match ch.name.as_str() {
                                "articulations" => marks.extend(
                                    ch.children
                                        .iter()
                                        .filter_map(|a| mark_for(XmlGroup::Articulations, a)),
                                ),
                                "fermata" => marks.extend(mark_for(XmlGroup::Fermata, ch)),
                                "ornaments" => {
                                    for o in &ch.children {
                                        match o.name.as_str() {
                                            "tremolo" => {
                                                let n = o.text.trim().parse::<u8>().unwrap_or(3).clamp(1, 4);
                                                tremolo = match o.attr("type") {
                                                    Some("unmeasured") => Tremolo::Buzz,
                                                    Some("start") | Some("stop") => tremolo,
                                                    _ => Tremolo::Strokes(n),
                                                };
                                            }
                                            "wavy-line" => {
                                                let num = o.attr("number").unwrap_or("1").to_string();
                                                match o.attr("type") {
                                                    Some("start") => {
                                                        let kind = if o
                                                            .attr("smufl")
                                                            .is_some_and(|v| v.contains("Vibrato"))
                                                        {
                                                            SpannerKind::Vibrato
                                                        } else {
                                                            SpannerKind::TrillLine
                                                        };
                                                        starts.push((Family::Trill, num, kind, line_dy(o)));
                                                    }
                                                    Some("stop") => stops.push((Family::Trill, num)),
                                                    _ => {}
                                                }
                                            }
                                            _ => marks.extend(mark_for(XmlGroup::Ornaments, o)),
                                        }
                                    }
                                }
                                "technical" => marks.extend(
                                    ch.children
                                        .iter()
                                        .filter(|x| x.name != "fingering")
                                        .filter_map(|x| mark_for(XmlGroup::Technical, x)),
                                ),
                                "arpeggiate" => {
                                    arpeggio = match ch.attr("direction") {
                                        Some("up") => Arpeggio::Up,
                                        Some("down") => Arpeggio::Down,
                                        _ => Arpeggio::Normal,
                                    }
                                }
                                "non-arpeggiate" => arpeggio = Arpeggio::Bracket,
                                "slur" => {
                                    let num = ch.attr("number").unwrap_or("1").to_string();
                                    match ch.attr("type") {
                                        Some("start") => {
                                            starts.push((Family::Slur, num, SpannerKind::Slur, line_dy(ch)))
                                        }
                                        Some("stop") => stops.push((Family::Slur, num)),
                                        _ => {}
                                    }
                                }
                                "glissando" | "slide" => {
                                    let num = ch.attr("number").unwrap_or("1").to_string();
                                    let kind = if ch.attr("line-type") == Some("wavy") {
                                        SpannerKind::WavyGlissando
                                    } else {
                                        SpannerKind::Glissando
                                    };
                                    match ch.attr("type") {
                                        Some("start") => starts.push((Family::Gliss, num, kind, line_dy(ch))),
                                        Some("stop") => stops.push((Family::Gliss, num)),
                                        _ => {}
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    // A trill line draws its own "tr": don't add the trill mark twice.
                    if starts.iter().any(|(_, _, k, _)| *k == SpannerKind::TrillLine) {
                        marks.retain(|m| m.id() != "trill");
                    }
                    if is_chord {
                        // A chord reaching into the other staff of a piano (its notes there say
                        // <staff>2</staff>): those notes become a chord of their own in that
                        // staff, at the same time and with the same length.
                        let here = raws
                            .iter()
                            .rposition(|r| r.staff == staff && r.voice == voice && r.onset == onset);
                        if here.is_none()
                            && let Some(main) =
                                raws.iter().rev().find(|r| r.voice == voice && r.onset == onset)
                            && let Some(n) = note
                        {
                            let mut event = Event::chord(vec![n], main.event.duration);
                            event.arpeggio = if arpeggio != Arpeggio::None {
                                arpeggio
                            } else {
                                main.event.arpeggio
                            };
                            let ticks = main.ticks;
                            raws.push(Raw {
                                staff,
                                voice,
                                onset,
                                ticks,
                                event,
                                starts,
                                stops,
                            });
                            continue;
                        }
                        let at =
                            here.or_else(|| raws.iter().rposition(|r| r.staff == staff && r.voice == voice));
                        if let Some(prev) = at.and_then(|i| raws.get_mut(i)) {
                            if let (Some(n), EventKind::Chord(notes)) = (note, &mut prev.event.kind)
                                && notes.len() < limits::MAX_CHORD_NOTES
                            {
                                notes.push(n);
                                notes.sort_by_key(|n| (n.pitch.diatonic(), n.pitch.alter));
                            }
                            for m in marks {
                                if !prev.event.articulations.contains(&m) {
                                    prev.event.articulations.push(m);
                                }
                            }
                            if arpeggio != Arpeggio::None {
                                prev.event.arpeggio = arpeggio;
                            }
                            prev.starts.extend(starts);
                            prev.stops.extend(stops);
                        }
                        continue;
                    }
                    let mut duration = c
                        .child_text("type")
                        .and_then(NoteValue::from_xml_name)
                        .map(|v| Duration::new(v, c.children_named("dot").count().min(4) as u8));
                    if let (Some(d), Some(tm)) = (duration.as_mut(), c.child("time-modification")) {
                        let a = tm.child_num("actual-notes").unwrap_or(1.0) as i64;
                        let n = tm.child_num("normal-notes").unwrap_or(1.0) as i64;
                        if (2..=32).contains(&a) && (1..=32).contains(&n) && a != n {
                            d.tuplet = Some(Tuplet {
                                actual: a as u8,
                                normal: n as u8,
                            });
                        }
                    }
                    // Trust the sounding duration when the written type disagrees (or is missing).
                    let duration = match duration {
                        Some(d) if u64::from(d.ticks()) == ticks => d,
                        _ => Duration::from_ticks(ticks.min(u64::from(u32::MAX)) as u32)
                            .or(duration)
                            .unwrap_or(Duration::new(NoteValue::Quarter, 0)),
                    };
                    let mut event = match note {
                        Some(n) => Event::chord(vec![n], duration),
                        None => Event::rest(duration),
                    };
                    marks.dedup();
                    event.articulations = marks;
                    event.tremolo = tremolo;
                    event.arpeggio = arpeggio;
                    for (i, l) in c.children_named("lyric").enumerate() {
                        let Some(text) = l.child_text("text").map(str::trim).filter(|t| !t.is_empty()) else {
                            continue;
                        };
                        let verse = l
                            .attr("number")
                            .and_then(|n| n.trim().parse::<usize>().ok())
                            .map(|n| n.max(1) - 1)
                            .unwrap_or(i);
                        let hyphen =
                            matches!(l.child_text("syllabic").map(str::trim), Some("begin" | "middle"));
                        let text = if hyphen {
                            format!("{text}-")
                        } else {
                            text.to_string()
                        };
                        event.set_lyric(verse, Some(clip(&text)));
                    }
                    if let Some(g) = graces.remove(&(staff, voice)) {
                        let (after, before): (Vec<Grace>, Vec<Grace>) = g.into_iter().partition(|g| g.after);
                        if !after.is_empty()
                            && let Some(prev) = raws
                                .iter_mut()
                                .rev()
                                .find(|r| r.staff == staff && r.voice == voice)
                        {
                            prev.event.grace.extend(after);
                        }
                        event.grace = before;
                    }
                    raws.push(Raw {
                        staff,
                        voice,
                        onset,
                        ticks,
                        event,
                        starts,
                        stops,
                    });
                    last_onset = onset;
                    t = t.saturating_add(ticks);
                }
                "backup" => {
                    let d = c.child_num("duration").unwrap_or(0.0).max(0.0) as u64;
                    t = t.saturating_sub(d.saturating_mul(u64::from(TPQ)) / divisions);
                }
                "forward" => {
                    let d = c.child_num("duration").unwrap_or(0.0).max(0.0) as u64;
                    t = t.saturating_add(d.saturating_mul(u64::from(TPQ)) / divisions);
                    reach = reach.max(t);
                }
                "harmony" => {
                    let staff = c.child_num("staff").map(|s| (s as usize).max(1) - 1).unwrap_or(0);
                    if let Some(text) = harmony_text(c) {
                        pending_text.push(((staff, None), t, text, true));
                        if let Some(p) = placement_attrs(&Element::default(), c) {
                            pending_chord_place.push(((staff, None), t, p));
                        }
                    }
                }
                "direction" => {
                    let staff = c.child_num("staff").map(|s| (s as usize).max(1) - 1).unwrap_or(0);
                    // The voice the direction belongs to, when it says.
                    let sv: Sv = (
                        staff,
                        c.child_text("voice").and_then(|v| v.trim().parse::<u32>().ok()),
                    );
                    // <offset>: the direction sits this many divisions before or after here.
                    let at = match c.child_num("offset") {
                        Some(o) if o.is_finite() => {
                            let d = (o * f64::from(TPQ) / divisions as f64).round() as i64;
                            (t as i64).saturating_add(d).max(0) as u64
                        }
                        _ => t,
                    };
                    let system_text = c.attr("system") == Some("only-top");
                    let has_tempo = c.path(&["direction-type", "metronome"]).is_some()
                        || c.child("sound").is_some_and(|s| s.attr("tempo").is_some());
                    let mut words_here: Option<String> = None;
                    let mut words_place: Option<Placement> = None;
                    let mut words_size: Option<u8> = None;
                    for dt in c.children_named("direction-type") {
                        for k in &dt.children {
                            match k.name.as_str() {
                                "dynamics" => {
                                    // Moved: above or below the staff, as the direction says.
                                    let below = c.attr("placement") != Some("above");
                                    let moved = placement_attrs(&Element::default(), k)
                                        .map(|p| Placement { below, ..p });
                                    for d in &k.children {
                                        let id = if d.name == "other-dynamics" {
                                            d.text.trim().to_string()
                                        } else {
                                            d.name.clone()
                                        };
                                        if let Some(dy) = Dynamic::from_id(&id) {
                                            pending_dyn.push((sv, at, dy, moved));
                                        }
                                    }
                                }
                                "words" => {
                                    let w = k.text.trim();
                                    if words_here.is_none() {
                                        words_place = placement_attrs(c, k).map(|p| words_alignment(k, p));
                                        // Only a size other than the default 10 points is kept.
                                        words_size = k
                                            .attr("font-size")
                                            .and_then(|v| v.trim().parse::<f64>().ok())
                                            .filter(|v| v.is_finite() && *v >= 1.0)
                                            .map(|v| v.round().min(96.0) as u8)
                                            // 10 pt is what staff text has anyway.
                                            .filter(|z| *z != 10);
                                    }
                                    if !w.is_empty() {
                                        words_here = Some(match words_here.take() {
                                            Some(prev) => format!("{prev} {w}"),
                                            None => w.to_string(),
                                        });
                                    }
                                }
                                "rehearsal" => {
                                    if first_part && let Some(info) = score.measures.get_mut(mi) {
                                        info.rehearsal = Some(clip(k.text.trim()));
                                        info.rehearsal_place = placement_attrs(c, k);
                                    }
                                }
                                "segno" => {
                                    if first_part && let Some(info) = score.measures.get_mut(mi) {
                                        info.jumps.push(Jump::Segno);
                                        info.marker_place = placement_attrs(c, k).or(info.marker_place);
                                    }
                                }
                                "coda" => {
                                    if first_part && let Some(info) = score.measures.get_mut(mi) {
                                        let j = if k.attr("smufl") == Some("codaSquare") {
                                            Jump::VariedCoda
                                        } else {
                                            Jump::Coda
                                        };
                                        info.jumps.push(j);
                                        info.marker_place = placement_attrs(c, k).or(info.marker_place);
                                    }
                                }
                                "metronome" => {
                                    if first_part
                                        && let Some(bpm) = k.child_num("per-minute")
                                        && let Some(info) = score.measures.get_mut(mi)
                                    {
                                        let unit = k
                                            .child_text("beat-unit")
                                            .and_then(|u| {
                                                BeatUnit::from_parts(
                                                    u.trim(),
                                                    k.child("beat-unit-dot").is_some(),
                                                )
                                            })
                                            .unwrap_or_default();
                                        info.tempo = Some(Tempo {
                                            bpm: bpm.clamp(10.0, 400.0).round() as u16,
                                            unit,
                                        });
                                    }
                                }
                                "wedge" => {
                                    let key = format!("wedge{}", k.attr("number").unwrap_or("1"));
                                    match k.attr("type") {
                                        Some("crescendo") => dir_marks.push((
                                            sv,
                                            at,
                                            DirMark::Start {
                                                key,
                                                kind: SpannerKind::Crescendo,
                                                dy: line_dy(k),
                                                spread: wedge_spread(k),
                                            },
                                        )),
                                        Some("diminuendo") => dir_marks.push((
                                            sv,
                                            at,
                                            DirMark::Start {
                                                key,
                                                kind: SpannerKind::Diminuendo,
                                                dy: line_dy(k),
                                                spread: wedge_spread(k),
                                            },
                                        )),
                                        Some("stop") => dir_marks.push((
                                            sv,
                                            at,
                                            DirMark::Stop {
                                                key,
                                                spread: wedge_spread(k),
                                            },
                                        )),
                                        _ => {}
                                    }
                                }
                                "octave-shift" => {
                                    let key = format!("8va{}", k.attr("number").unwrap_or("1"));
                                    let size =
                                        k.attr("size").and_then(|s| s.parse::<i32>().ok()).unwrap_or(8);
                                    let oct = match size {
                                        15 => 2,
                                        22 => 3,
                                        _ => 1,
                                    };
                                    match k.attr("type") {
                                        // "down": the notes are printed lower than they sound → 8va.
                                        Some("down") => dir_marks.push((
                                            sv,
                                            at,
                                            DirMark::Start {
                                                key,
                                                kind: SpannerKind::Ottava(oct),
                                                dy: line_dy(k),
                                                spread: wedge_spread(k),
                                            },
                                        )),
                                        Some("up") => dir_marks.push((
                                            sv,
                                            at,
                                            DirMark::Start {
                                                key,
                                                kind: SpannerKind::Ottava(-oct),
                                                dy: line_dy(k),
                                                spread: wedge_spread(k),
                                            },
                                        )),
                                        Some("stop") => dir_marks.push((
                                            sv,
                                            at,
                                            DirMark::Stop {
                                                key,
                                                spread: wedge_spread(k),
                                            },
                                        )),
                                        _ => {}
                                    }
                                }
                                "pedal" => {
                                    let key = "pedal".to_string();
                                    match k.attr("type") {
                                        Some("start") => dir_marks.push((
                                            sv,
                                            at,
                                            DirMark::Start {
                                                key,
                                                kind: SpannerKind::Pedal,
                                                dy: line_dy(k),
                                                spread: wedge_spread(k),
                                            },
                                        )),
                                        Some("stop") => dir_marks.push((
                                            sv,
                                            at,
                                            DirMark::Stop {
                                                key,
                                                spread: wedge_spread(k),
                                            },
                                        )),
                                        // Released and pressed again on this note.
                                        Some("change") => {
                                            dir_marks.push((sv, at, DirMark::Change { key, dy: line_dy(k) }))
                                        }
                                        _ => {}
                                    }
                                }
                                "dashes" | "bracket" => {
                                    let key = format!("line{}", k.attr("number").unwrap_or("1"));
                                    match k.attr("type") {
                                        Some("start") => {
                                            let w =
                                                words_here.clone().unwrap_or_default().to_ascii_lowercase();
                                            let kind = if w.starts_with("cresc") {
                                                Some(SpannerKind::CrescendoLine)
                                            } else if w.starts_with("dim") || w.starts_with("decresc") {
                                                Some(SpannerKind::DiminuendoLine)
                                            } else if w.starts_with("let ring") {
                                                Some(SpannerKind::LetRing)
                                            } else if w.starts_with("p.m") {
                                                Some(SpannerKind::PalmMute)
                                            } else {
                                                None
                                            };
                                            if let Some(kind) = kind {
                                                words_here = None;
                                                dir_marks.push((
                                                    sv,
                                                    at,
                                                    DirMark::Start {
                                                        key,
                                                        kind,
                                                        dy: line_dy(k),
                                                        spread: wedge_spread(k),
                                                    },
                                                ));
                                            }
                                        }
                                        Some("stop") => dir_marks.push((
                                            sv,
                                            at,
                                            DirMark::Stop {
                                                key,
                                                spread: wedge_spread(k),
                                            },
                                        )),
                                        _ => {}
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    // Any of the direction's types (a tempo word may come first).
                    let has_metronome = c
                        .children_named("direction-type")
                        .any(|dt| dt.child("metronome").is_some());
                    if let Some(s) = c.child("sound")
                        && first_part
                        && let Some(tempo) = s.attr("tempo").and_then(|v| v.parse::<f64>().ok())
                        && tempo.is_finite()
                    {
                        let bpm = tempo.clamp(10.0, 400.0);
                        // A tempo word that repeats the current tempo doesn't change it.
                        let current = if mi == 0 {
                            None
                        } else {
                            Some(score.tempo_at(mi - 1))
                        };
                        // A metronome mark already read keeps its beat unit.
                        let marked = has_metronome && score.measures.get(mi).and_then(|i| i.tempo).is_some();
                        if !marked
                            && (has_metronome || current.is_none_or(|c| (c - bpm).abs() > 0.01))
                            && let Some(info) = score.measures.get_mut(mi)
                        {
                            info.tempo = Some(Tempo::quarter(bpm.round() as u16));
                        }
                    }
                    // An instrument change: a new MIDI program in the direction's sound, with words
                    // such as "To Flute".
                    if let Some(program) = c
                        .path(&["sound", "midi-instrument", "midi-program"])
                        .and_then(|p| p.text.trim().parse::<i32>().ok())
                    {
                        let words = words_here.take().unwrap_or_default();
                        let name = words
                            .strip_prefix("To ")
                            .or_else(|| words.strip_prefix("to "))
                            .unwrap_or(&words)
                            .trim()
                            .to_string();
                        instrument_change = Some(InstrumentChange {
                            name: clip(if name.is_empty() { "Instrument" } else { &name }),
                            abbreviation: String::new(),
                            program: (program - 1).clamp(0, 127) as u8,
                        });
                    }
                    if let Some(w) = words_here {
                        if let Some(j) = jump_from_words(&w) {
                            if first_part && let Some(info) = score.measures.get_mut(mi) {
                                info.jumps.push(j);
                                if j.at_end() && words_place.is_some() {
                                    info.jump_place = words_place;
                                }
                            }
                        } else if has_tempo {
                            if first_part && let Some(info) = score.measures.get_mut(mi) {
                                info.tempo_text = Some(clip(&w));
                            }
                        } else if system_text {
                            if first_part && let Some(info) = score.measures.get_mut(mi) {
                                info.text = Some(clip(&w));
                            }
                        } else {
                            if let Some(p) = words_place {
                                pending_place.push((sv, at, p));
                            }
                            if let Some(z) = words_size {
                                pending_size.push((sv, at, z));
                            }
                            pending_text.push((sv, at, w, false));
                        }
                    }
                }
                "sound" => {
                    if first_part
                        && let Some(tempo) = c.attr("tempo").and_then(|v| v.parse::<f64>().ok())
                        && tempo.is_finite()
                        && let Some(info) = score.measures.get_mut(mi)
                    {
                        info.tempo = Some(Tempo::quarter(tempo.clamp(10.0, 400.0).round() as u16));
                    }
                }
                "barline" if first_part => {
                    let info = score
                        .measures
                        .get_mut(mi)
                        .ok_or(Error::Invalid("measure".into()))?;
                    let right = c.attr("location").unwrap_or("right") == "right";
                    if let Some(r) = c.child("repeat") {
                        match r.attr("direction") {
                            Some("backward") => info.barline = Barline::RepeatEnd,
                            Some("forward") => info.repeat_start = true,
                            _ => {}
                        }
                    } else if right {
                        match c.child_text("bar-style") {
                            Some("light-heavy") => info.barline = Barline::Final,
                            Some("light-light") => info.barline = Barline::Double,
                            Some("none") => info.barline = Barline::Hidden,
                            _ => {}
                        }
                    }
                    if let Some(e) = c.child("ending") {
                        let num = e
                            .attr("number")
                            .and_then(|n| n.split([',', ' ']).next())
                            .and_then(|n| n.trim().parse::<u8>().ok())
                            .unwrap_or(1)
                            .clamp(1, 9);
                        match e.attr("type") {
                            Some("start") => {
                                open_ending = Some((num, mi));
                                let label = e.text.trim();
                                ending_label =
                                    (!label.is_empty() && label != format!("{num}.")).then(|| clip(label));
                            }
                            Some("stop") | Some("discontinue") => {
                                let (n, from) = open_ending.take().unwrap_or((num, mi));
                                for m in from..=mi {
                                    if let Some(x) = score.measures.get_mut(m) {
                                        x.volta = Some(n);
                                        x.volta_text = ending_label.clone();
                                    }
                                }
                                ending_label = None;
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }

        // Attach dynamics and texts to the event that starts at (or right after) their position.
        let target = |raws: &mut Vec<Raw>, (staff, voice): Sv, at: u64| -> Option<usize> {
            let s = staff.min(staves - 1);
            raws.iter()
                .enumerate()
                .filter(|(_, r)| r.staff == s && r.onset >= at)
                // The voice it names first, at the time; else the lowest voice there.
                .min_by_key(|(_, r)| (r.onset, voice.is_some_and(|v| v != r.voice), r.voice))
                .map(|(i, _)| i)
                .or_else(|| {
                    raws.iter()
                        .enumerate()
                        .filter(|(_, r)| r.staff == s)
                        .max_by_key(|(_, r)| r.onset)
                        .map(|(i, _)| i)
                })
        };
        for (staff, at, dy, moved) in pending_dyn {
            if let Some(i) = target(&mut raws, staff, at)
                && let Some(r) = raws.get_mut(i)
                && r.event.dynamic.is_none()
            {
                r.event.dynamic = Some(dy);
                r.event.dynamic_place = moved;
            }
        }
        for (staff, at, p) in pending_place {
            if let Some(i) = target(&mut raws, staff, at)
                && let Some(r) = raws.get_mut(i)
            {
                r.event.text_place = Some(p);
            }
        }
        for (staff, at, p) in pending_chord_place {
            if let Some(i) = target(&mut raws, staff, at)
                && let Some(r) = raws.get_mut(i)
            {
                r.event.chord_place = Some(p);
            }
        }
        for (staff, at, z) in pending_size {
            if let Some(i) = target(&mut raws, staff, at)
                && let Some(r) = raws.get_mut(i)
            {
                r.event.text_size = Some(z);
            }
        }
        for (staff, at, text, chord) in pending_text {
            if let Some(i) = target(&mut raws, staff, at)
                && let Some(r) = raws.get_mut(i)
            {
                if chord {
                    r.event.chord_symbol = Some(text);
                } else {
                    r.event.text = Some(match r.event.text.take() {
                        Some(prev) => clip(&format!("{prev} {text}")),
                        None => clip(&text),
                    });
                }
            }
        }

        // A measure shorter than its time signature (pickup, split measure) keeps its length;
        // implicit="yes" leaves it out of the numbering.
        // A measure holding more than its time signature allows (any part) grows to hold it,
        // as other programs show it, instead of losing notes.
        // Grace notes with no note after them in the measure end the note before (a trill's
        // turn): graces after that note.
        for ((staff, voice), list) in graces.drain() {
            if let Some(prev) = raws
                .iter_mut()
                .rev()
                .find(|r| r.staff == staff && r.voice == voice)
            {
                for mut g in list {
                    if prev.event.grace.len() < limits::MAX_GRACE {
                        g.after = true;
                        prev.event.grace.push(g);
                    }
                }
            }
        }
        // (Only notes count: other programs write a full-measure rest in a pickup.)
        let content = raws
            .iter()
            .map(|r| r.onset + r.ticks)
            .max()
            .unwrap_or(0)
            .max(reach);
        let notes_end = raws
            .iter()
            .filter(|r| !matches!(r.event.kind, scoreart_model::EventKind::Rest))
            .map(|r| r.onset + r.ticks)
            .max()
            .unwrap_or(0);
        let now = u64::from(score.measure_ticks(mi));
        let full = u64::from(score.time_at(mi).measure_ticks());
        if let Some(info) = score.measures.get_mut(mi) {
            // (Durations of other programs are rounded: a few ticks off is the full measure.)
            let slack = u64::from(TPQ / 64);
            if first_part && content > 0 && content + slack < full {
                info.actual = u32::try_from(content).ok();
            }
            if notes_end > now + slack && notes_end <= u64::from(TPQ) * 512 {
                info.actual = u32::try_from(notes_end).ok();
            }
            if first_part && m_el.attr("implicit") == Some("yes") {
                info.uncounted = true;
            }
        }
        // Group into staves and voices; voice numbers map to indices in ascending order per staff.
        let mut pm = PartMeasure {
            instrument_change: instrument_change.take(),
            ..PartMeasure::default()
        };
        // Where each raw ended up: (staff, voice index, onset tick).
        let mut placed: Vec<Option<(usize, usize, u32)>> = vec![None; raws.len()];
        for s in 0..staves {
            let mut sm = StaffMeasure {
                voices: Vec::new(),
                clef: clef_changes.get(&s).copied(),
                measure_repeat: repeat_staves.get(s).copied().unwrap_or(false),
                ..StaffMeasure::default()
            };
            let mut numbers: Vec<u32> = raws.iter().filter(|r| r.staff == s).map(|r| r.voice).collect();
            numbers.sort_unstable();
            numbers.dedup();
            for (vi, vn) in numbers.into_iter().take(limits::MAX_VOICES).enumerate() {
                let mut v = Voice::default();
                let mut pos: u64 = 0;
                let mut items: Vec<(usize, &Raw)> = raws
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.staff == s && r.voice == vn)
                    .collect();
                items.sort_by_key(|(_, r)| r.onset);
                // Other programs round durations (a triplet in 256ths of a quarter): a start a
                // few divisions off a sixteenth or a triplet sixteenth is that position.
                let tol = (5 * u64::from(TPQ) / divisions.max(1)).min(u64::from(TPQ / 48));
                for (ri, r) in items {
                    let mut at = r.onset;
                    if at != pos {
                        let grid = |g: u64| (at + g / 2) / g * g;
                        let snap = [grid(u64::from(TPQ / 16)), grid(u64::from(TPQ / 12))]
                            .into_iter()
                            .min_by_key(|x| x.abs_diff(at))
                            .unwrap_or(at);
                        if pos.abs_diff(at) <= tol {
                            at = pos;
                        } else if snap.abs_diff(at) <= tol && snap >= pos {
                            at = snap;
                        }
                    }
                    if at > pos {
                        for d in Duration::fill((at - pos).min(u64::from(u32::MAX)) as u32) {
                            v.events.push(Event::rest(d));
                        }
                        pos = at;
                    }
                    if at < pos {
                        continue; // overlapping events in one voice: keep the first
                    }
                    let pieces = split_event(&r.event, r.ticks);
                    // The voice goes on after what it shows (exact values), not after the
                    // rounded duration; a longer duration leaves a gap that the next start fills.
                    let shown: u64 = pieces.iter().map(|e| u64::from(e.ticks())).sum();
                    v.events.extend(pieces);
                    if let Some(p) = placed.get_mut(ri) {
                        *p = Some((s, vi, pos.min(u64::from(u32::MAX)) as u32));
                    }
                    pos = pos.saturating_add(shown);
                    if v.events.len() >= limits::MAX_EVENTS_PER_VOICE {
                        break;
                    }
                }
                sm.voices.push(v);
            }
            pm.staves.push(sm);
        }

        // Lines on notes.
        for (ri, r) in raws.iter().enumerate() {
            let Some(Some((s, v, tick))) = placed.get(ri).copied() else {
                continue;
            };
            let here = Anchor { measure: mi, tick };
            // A stop closes the line open before this note; one with nothing open belongs to a
            // line that starts and ends on this note (a trill line over one long note).
            let mut unmatched: Vec<(Family, String)> = Vec::new();
            for (fam, num) in &r.stops {
                if let Some((kind, start, dy)) = open_note.remove(&(s, v, *fam, num.clone())) {
                    score.spanners.push(Spanner {
                        kind,
                        part: pi,
                        staff: s,
                        voice: v,
                        start,
                        end: here,
                        dy,
                        spread: 0,
                    });
                } else {
                    unmatched.push((*fam, num.clone()));
                }
            }
            for (fam, num, kind, dy) in &r.starts {
                open_note.insert((s, v, *fam, num.clone()), (*kind, here, *dy));
            }
            for (fam, num) in unmatched {
                if let Some(&(kind, start, dy)) = open_note.get(&(s, v, fam, num.clone()))
                    && start == here
                {
                    open_note.remove(&(s, v, fam, num));
                    score.spanners.push(Spanner {
                        kind,
                        part: pi,
                        staff: s,
                        voice: v,
                        start,
                        end: here,
                        dy,
                        spread: 0,
                    });
                }
            }
        }
        // Lines from directions, anchored to the voice they name (else voice 1) of their staff.
        for ((staff, xml_voice), at, mark) in dir_marks {
            let s = staff.min(staves - 1);
            // The voice's place among the staff's voices of this measure, as they were built.
            let named = xml_voice.and_then(|vn| {
                let mut numbers: Vec<u32> = raws.iter().filter(|r| r.staff == s).map(|r| r.voice).collect();
                numbers.sort_unstable();
                numbers.dedup();
                numbers.iter().position(|n| *n == vn)
            });
            let voice_of = |vi: usize| -> Vec<u32> {
                pm.staves
                    .get(s)
                    .and_then(|sm| sm.voices.get(vi).or(sm.voices.first()))
                    .map(|v| v.onsets())
                    .unwrap_or_default()
            };
            let vi = named.unwrap_or(0);
            let onsets: Vec<u32> = voice_of(vi);
            let at32 = at.min(u64::from(u32::MAX)) as u32;
            match mark {
                DirMark::Start {
                    key,
                    kind,
                    dy,
                    spread,
                } => {
                    // The note nearest to where the line starts (a start placed between notes
                    // by <offset> belongs to the closer one; the later one on a tie).
                    let tick = onsets
                        .iter()
                        .copied()
                        .min_by_key(|o| (o.abs_diff(at32), u32::MAX - *o))
                        .unwrap_or(0);
                    open_dir.insert((s, key), (kind, vi, Anchor { measure: mi, tick }, dy, spread));
                }
                DirMark::Stop {
                    key,
                    spread: stop_spread,
                } => {
                    let tick = onsets
                        .iter()
                        .copied()
                        .filter(|o| *o < at32)
                        .max()
                        .or(onsets.first().copied())
                        .unwrap_or(0);
                    if let Some((kind, v, start, dy, spread)) = open_dir.remove(&(s, key)) {
                        score.spanners.push(Spanner {
                            kind,
                            part: pi,
                            staff: s,
                            voice: v,
                            start,
                            end: Anchor { measure: mi, tick },
                            dy,
                            spread: spread.max(stop_spread),
                        });
                    }
                }
                DirMark::Change { key, dy } => {
                    // The note it stands before: the old pedal ends there, the new one starts.
                    let tick = onsets
                        .iter()
                        .copied()
                        .min_by_key(|o| (o.abs_diff(at32), u32::MAX - *o))
                        .unwrap_or(0);
                    let here = Anchor { measure: mi, tick };
                    if let Some((kind, v, start, old_dy, spread)) = open_dir.remove(&(s, key.clone())) {
                        score.spanners.push(Spanner {
                            kind,
                            part: pi,
                            staff: s,
                            voice: v,
                            start,
                            end: here,
                            dy: old_dy,
                            spread,
                        });
                    }
                    open_dir.insert((s, key), (SpannerKind::Pedal, vi, here, dy, 0));
                }
            }
        }
        measures.push(pm);
    }

    let mut clef_list: Vec<Clef> = (0..staves)
        .map(|s| clefs.get(&s).copied().unwrap_or(Clef::Treble))
        .collect();
    if staves == 2
        && !clefs.contains_key(&1)
        && let Some(c) = clef_list.get_mut(1)
    {
        *c = Clef::Bass;
    }
    Ok(Part {
        id,
        name,
        abbreviation,
        program,
        clefs: clef_list,
        transpose: transpose.clamped(),
        measures,
        sound: Default::default(),
        hidden,
        hide_empty: Vec::new(),
        small,
        harmony: Default::default(),
    })
}
