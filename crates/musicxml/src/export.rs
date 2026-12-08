//! [`Score`] → MusicXML 4.0 score-partwise.

use std::collections::HashMap;
use std::fmt::Write as _;

use scoreart_model::marks::XmlGroup;
use scoreart_model::{
    Accidental, Arpeggio, Barline, Clef, Event, EventKind, Jump, MeasureInfo, PageFormat, Pitch, Placement,
    PlaybackStyle, Score, Spanner, SpannerKind, TPQ, TextSettings, TimeSymbol, Tremolo,
};

use crate::dom::esc;

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// The coarsest `<divisions>` that represents every duration in the score exactly.
fn divisions(score: &Score) -> u32 {
    let mut g = TPQ;
    for p in &score.parts {
        for pm in &p.measures {
            for sm in &pm.staves {
                for v in &sm.voices {
                    for e in &v.events {
                        g = gcd(g, e.ticks());
                    }
                }
            }
        }
    }
    (TPQ / g.max(1)).max(1)
}

fn clef_xml(c: Clef, number: Option<usize>) -> String {
    let (sign, line, oct) = match c {
        Clef::Treble => ("G", 2, 0),
        Clef::Treble8vb => ("G", 2, -1),
        Clef::Bass => ("F", 4, 0),
        Clef::Alto => ("C", 3, 0),
        Clef::Tenor => ("C", 4, 0),
        Clef::Percussion => ("percussion", 0, 0),
    };
    let num = number
        .map(|n| format!(" number=\"{}\"", n + 1))
        .unwrap_or_default();
    let mut s = format!("<clef{num}><sign>{sign}</sign>");
    if line > 0 {
        let _ = write!(s, "<line>{line}</line>");
    }
    if oct != 0 {
        let _ = write!(s, "<clef-octave-change>{oct}</clef-octave-change>");
    }
    s.push_str("</clef>");
    s
}

/// Lines written on notes (`<notations>`) rather than as directions.
fn on_note(k: SpannerKind) -> bool {
    matches!(
        k,
        SpannerKind::Slur
            | SpannerKind::Glissando
            | SpannerKind::WavyGlissando
            | SpannerKind::TrillLine
            | SpannerKind::Vibrato
    )
}

/// Spanner endpoints of one part keyed by (staff, voice, measure, tick).
#[derive(Default)]
struct Lines<'a> {
    starts: HashMap<(usize, usize, usize, u32), Vec<(&'a Spanner, usize)>>,
    stops: HashMap<(usize, usize, usize, u32), Vec<(&'a Spanner, usize)>>,
}

fn lines_of(score: &Score, part: usize) -> Lines<'_> {
    let mut l = Lines::default();
    let mut count: HashMap<&'static str, usize> = HashMap::new();
    for sp in score.spanners.iter().filter(|s| s.part == part) {
        let family = match sp.kind {
            SpannerKind::Slur => "slur",
            SpannerKind::Glissando | SpannerKind::WavyGlissando => "gliss",
            SpannerKind::TrillLine | SpannerKind::Vibrato => "wavy",
            SpannerKind::Crescendo | SpannerKind::Diminuendo => "wedge",
            SpannerKind::Ottava(_) => "octave",
            SpannerKind::Pedal => "pedal",
            _ => "dashes",
        };
        let c = count.entry(family).or_insert(0);
        let number = *c % 6 + 1;
        *c += 1;
        // Written where a note of the voice starts: an end that edits left between notes (or in
        // a voice that is gone) goes to the note sounding there, so the line is never lost.
        let (sv, st) = snap(score, sp, sp.start.measure, sp.start.tick);
        let (ev, et) = snap(score, sp, sp.end.measure, sp.end.tick);
        l.starts
            .entry((sp.staff, sv, sp.start.measure, st))
            .or_default()
            .push((sp, number));
        l.stops
            .entry((sp.staff, ev, sp.end.measure, et))
            .or_default()
            .push((sp, number));
    }
    l
}

/// The voice and onset of the event sounding at `tick` in a line's voice (else the first voice
/// with notes) of its staff and `measure`.
fn snap(score: &Score, sp: &Spanner, measure: usize, tick: u32) -> (usize, u32) {
    let Some(sm) = score.staff_measure(sp.part, sp.staff, measure) else {
        return (sp.voice, tick);
    };
    let voice = if sm.voices.get(sp.voice).is_some_and(|v| !v.events.is_empty()) {
        sp.voice
    } else {
        sm.voices
            .iter()
            .position(|v| !v.events.is_empty())
            .unwrap_or(sp.voice)
    };
    let onset = sm
        .voices
        .get(voice)
        .map(|v| v.onsets().into_iter().filter(|o| *o <= tick).max().unwrap_or(0))
        .unwrap_or(tick);
    (voice, onset)
}

/// A hairpin opened wider or narrower: ` spread="…"` (tenths), on its open end.
fn spread(sp: &Spanner) -> String {
    if sp.spread == 0 {
        String::new()
    } else {
        format!(" spread=\"{}\"", sp.spread)
    }
}

/// A moved line: ` relative-y="…"` (tenths, up) on its start, or nothing.
fn rel_y(sp: &Spanner) -> String {
    if sp.dy == 0 {
        String::new()
    } else {
        format!(" relative-y=\"{}\"", -i32::from(sp.dy))
    }
}

fn direction(x: &mut String, placement: &str, body: &str, staff: Option<usize>, extra: &str) {
    direction_in(x, placement, body, None, staff, extra);
}

/// A direction that belongs to a note of `voice` (a dynamic or text of a second voice stays
/// with its voice).
fn direction_in(
    x: &mut String,
    placement: &str,
    body: &str,
    voice: Option<usize>,
    staff: Option<usize>,
    extra: &str,
) {
    let voice_el = voice.map(|v| format!("<voice>{v}</voice>")).unwrap_or_default();
    let staff_el = staff.map(|s| format!("<staff>{s}</staff>")).unwrap_or_default();
    let _ = writeln!(
        x,
        "      <direction placement=\"{placement}\"{extra}><direction-type>{body}</direction-type>{voice_el}{staff_el}</direction>"
    );
}

fn line_start_direction(
    x: &mut String,
    sp: &Spanner,
    number: usize,
    voice: Option<usize>,
    staff: Option<usize>,
) {
    match sp.kind {
        SpannerKind::Crescendo => direction_in(
            x,
            "below",
            &format!("<wedge type=\"crescendo\" number=\"{number}\"{}/>", rel_y(sp)),
            voice,
            staff,
            "",
        ),
        SpannerKind::Diminuendo => direction_in(
            x,
            "below",
            &format!(
                "<wedge type=\"diminuendo\" number=\"{number}\"{}{}/>",
                rel_y(sp),
                spread(sp)
            ),
            voice,
            staff,
            "",
        ),
        SpannerKind::Ottava(o) => {
            let size = match o.abs() {
                2 => 15,
                3 => 22,
                _ => 8,
            };
            let (ty, place) = if o > 0 { ("down", "above") } else { ("up", "below") };
            direction_in(
                x,
                place,
                &format!(
                    "<octave-shift type=\"{ty}\" size=\"{size}\" number=\"{number}\"{}/>",
                    rel_y(sp)
                ),
                voice,
                staff,
                "",
            );
        }
        SpannerKind::Pedal => direction_in(
            x,
            "below",
            &format!("<pedal type=\"start\" line=\"no\"{}/>", rel_y(sp)),
            voice,
            staff,
            "",
        ),
        SpannerKind::CrescendoLine
        | SpannerKind::DiminuendoLine
        | SpannerKind::LetRing
        | SpannerKind::PalmMute => {
            let (word, place) = match sp.kind {
                SpannerKind::CrescendoLine => ("cresc.", "below"),
                SpannerKind::DiminuendoLine => ("dim.", "below"),
                SpannerKind::LetRing => ("let ring", "above"),
                _ => ("P.M.", "above"),
            };
            let _ = writeln!(
                x,
                "      <direction placement=\"{place}\"><direction-type><words>{word}</words></direction-type><direction-type><dashes type=\"start\" number=\"{number}\"{}/></direction-type>{}{}</direction>",
                rel_y(sp),
                voice.map(|v| format!("<voice>{v}</voice>")).unwrap_or_default(),
                staff.map(|s| format!("<staff>{s}</staff>")).unwrap_or_default()
            );
        }
        _ => {}
    }
}

fn line_stop_direction(
    x: &mut String,
    sp: &Spanner,
    number: usize,
    voice: Option<usize>,
    staff: Option<usize>,
) {
    match sp.kind {
        SpannerKind::Crescendo | SpannerKind::Diminuendo => direction_in(
            x,
            "below",
            &format!(
                "<wedge type=\"stop\" number=\"{number}\"{}/>",
                if sp.kind == SpannerKind::Crescendo {
                    spread(sp)
                } else {
                    String::new()
                }
            ),
            voice,
            staff,
            "",
        ),
        SpannerKind::Ottava(o) => {
            let size = match o.abs() {
                2 => 15,
                3 => 22,
                _ => 8,
            };
            direction_in(
                x,
                "above",
                &format!("<octave-shift type=\"stop\" size=\"{size}\" number=\"{number}\"/>"),
                voice,
                staff,
                "",
            );
        }
        SpannerKind::Pedal => {
            direction_in(x, "below", "<pedal type=\"stop\" line=\"no\"/>", voice, staff, "")
        }
        SpannerKind::CrescendoLine
        | SpannerKind::DiminuendoLine
        | SpannerKind::LetRing
        | SpannerKind::PalmMute => direction_in(
            x,
            "below",
            &format!("<dashes type=\"stop\" number=\"{number}\"/>"),
            voice,
            staff,
            "",
        ),
        _ => {}
    }
}

/// `<harmony>` from chord-symbol text such as "F#m7/C#".
/// A chord symbol; `place`: moved from its own place (relative-x/-y, tenths, y up).
fn harmony(x: &mut String, text: &str, staff: Option<usize>, place: Option<Placement>) {
    let mut chars = text.chars().peekable();
    let Some(root) = chars
        .next()
        .filter(|c| matches!(c.to_ascii_uppercase(), 'A'..='G'))
    else {
        // Not a parseable chord: keep it as text.
        direction(x, "above", &format!("<words>{}</words>", esc(text)), staff, "");
        return;
    };
    let mut alter = 0;
    if let Some(c) = chars.peek().copied()
        && (c == '#' || c == 'b' || c == '♯' || c == '♭')
    {
        alter = if c == '#' || c == '♯' { 1 } else { -1 };
        chars.next();
    }
    let rest: String = chars.collect();
    let (suffix, bass) = match rest.rsplit_once('/') {
        Some((s, b))
            if b.chars()
                .next()
                .is_some_and(|c| matches!(c.to_ascii_uppercase(), 'A'..='G')) =>
        {
            (s.to_string(), Some(b.to_string()))
        }
        _ => (rest.clone(), None),
    };
    let kind = match suffix.as_str() {
        "" => "major",
        "m" | "min" | "-" => "minor",
        "7" => "dominant",
        "maj7" | "M7" => "major-seventh",
        "m7" | "min7" | "-7" => "minor-seventh",
        "dim" | "o" => "diminished",
        "dim7" | "o7" => "diminished-seventh",
        "+" | "aug" => "augmented",
        "m7b5" | "ø" => "half-diminished",
        "sus4" | "sus" => "suspended-fourth",
        "sus2" => "suspended-second",
        "6" => "major-sixth",
        "m6" => "minor-sixth",
        "9" => "dominant-ninth",
        "5" => "power",
        _ => "other",
    };
    let rel = place
        .map(|p| format!(" relative-x=\"{}\" relative-y=\"{}\"", p.dx, -p.dy))
        .unwrap_or_default();
    let mut h = format!(
        "      <harmony{rel}><root><root-step>{}</root-step>",
        root.to_ascii_uppercase()
    );
    if alter != 0 {
        let _ = write!(h, "<root-alter>{alter}</root-alter>");
    }
    let _ = write!(h, "</root><kind text=\"{}\">{kind}</kind>", esc(&suffix));
    if let Some(b) = bass {
        let mut bc = b.chars();
        if let Some(step) = bc.next() {
            let _ = write!(h, "<bass><bass-step>{}</bass-step>", step.to_ascii_uppercase());
            match bc.next() {
                Some('#') | Some('♯') => h.push_str("<bass-alter>1</bass-alter>"),
                Some('b') | Some('♭') => h.push_str("<bass-alter>-1</bass-alter>"),
                _ => {}
            }
            h.push_str("</bass>");
        }
    }
    if let Some(s) = staff {
        let _ = write!(h, "<staff>{s}</staff>");
    }
    h.push_str("</harmony>\n");
    x.push_str(&h);
}

const STANDARD_DYNAMICS: &[&str] = &[
    "p", "pp", "ppp", "pppp", "ppppp", "pppppp", "f", "ff", "fff", "ffff", "fffff", "ffffff", "mp", "mf",
    "sf", "sfp", "sfpp", "fp", "rf", "rfz", "sfz", "sffz", "fz", "n", "pf",
];

fn jump_words(j: Jump) -> Option<(&'static str, &'static str)> {
    let sound = match j {
        Jump::Fine => " fine=\"yes\"",
        Jump::DaCapo | Jump::DaCapoAlFine | Jump::DaCapoAlCoda => " dacapo=\"yes\"",
        Jump::DalSegno | Jump::DalSegnoAlFine | Jump::DalSegnoAlCoda => " dalsegno=\"1\"",
        Jump::ToCoda => " tocoda=\"1\"",
        _ => "",
    };
    j.text().map(|t| (t, sound))
}

pub fn write(score: &Score) -> String {
    write_laid_out(score, &[])
}

/// Writes the score with the systems and pages ScoreArt laid it out in: `starts` holds the first
/// measure of every system after the first and whether it begins a new page. They are written
/// as `<print new-system/new-page>`, so other programs show the same lines and pages; the
/// user's own breaks are listed apart, so ScoreArt keeps only those when it opens the file.
pub fn write_laid_out(score: &Score, starts: &[(usize, bool)]) -> String {
    let div = divisions(score);
    // Sections that count from 1 again: the measures are numbered as printed.
    let restarts = score
        .measures
        .iter()
        .any(|i| i.section.is_some_and(|s| s.restart_numbers));
    // (In u64: a long note in fine divisions overflows u32.)
    let per_tick = |t: u32| -> u64 { u64::from(t) * u64::from(div) / u64::from(TPQ) };
    let mut x = String::new();
    x.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n");
    x.push_str("<!DOCTYPE score-partwise PUBLIC \"-//Recordare//DTD MusicXML 4.0 Partwise//EN\" \"http://www.musicxml.org/dtds/partwise.dtd\">\n");
    x.push_str("<score-partwise version=\"4.0\">\n");
    let m = &score.meta;
    if !m.title.is_empty() {
        let _ = writeln!(x, "  <work><work-title>{}</work-title></work>", esc(&m.title));
    }
    if !m.subtitle.is_empty() {
        let _ = writeln!(x, "  <movement-title>{}</movement-title>", esc(&m.subtitle));
    }
    x.push_str("  <identification>\n");
    if !m.composer.is_empty() {
        let _ = writeln!(x, "    <creator type=\"composer\">{}</creator>", esc(&m.composer));
    }
    if !m.lyricist.is_empty() {
        let _ = writeln!(x, "    <creator type=\"lyricist\">{}</creator>", esc(&m.lyricist));
    }
    if !m.copyright.is_empty() {
        let _ = writeln!(x, "    <rights>{}</rights>", esc(&m.copyright));
    }
    let _ = writeln!(
        x,
        "    <encoding><software>ScoreArt {}</software><supports element=\"accidental\" type=\"no\"/><supports element=\"stem\" type=\"no\"/></encoding>",
        env!("CARGO_PKG_VERSION")
    );
    let mut misc = String::new();
    if score.playback != PlaybackStyle::default() {
        let _ = write!(
            misc,
            "<miscellaneous-field name=\"scoreart-reverb\">{}</miscellaneous-field><miscellaneous-field name=\"scoreart-humanize\">{}</miscellaneous-field><miscellaneous-field name=\"scoreart-optimize\">{}</miscellaneous-field>",
            score.playback.reverb,
            if score.playback.humanize { "yes" } else { "no" },
            if score.playback.optimize { "yes" } else { "no" }
        );
    }
    // Text styles and text blocks (MusicXML has no place for them).
    let texts = TextSettings::of(score);
    if texts != TextSettings::default()
        && let Ok(j) = serde_json::to_string(&texts)
    {
        let _ = write!(
            misc,
            "<miscellaneous-field name=\"scoreart-text\">{}</miscellaneous-field>",
            esc(&j)
        );
    }
    // Page settings MusicXML has no place for (music margins, vertical fill, …).
    if score.page.clamped() != PageFormat::default()
        && let Ok(j) = serde_json::to_string(&score.page.clamped())
    {
        let _ = write!(
            misc,
            "<miscellaneous-field name=\"scoreart-page\">{}</miscellaneous-field>",
            esc(&j)
        );
    }
    if !starts.is_empty()
        || score
            .measures
            .iter()
            .any(|i| i.frame_after.is_some() || i.system_break || i.page_break)
    {
        let user = |page: bool| -> Vec<usize> {
            score
                .measures
                .iter()
                .enumerate()
                .filter(|(_, i)| {
                    if page {
                        i.page_break
                    } else {
                        i.system_break && !i.page_break
                    }
                })
                .map(|(m, _)| m)
                .collect()
        };
        let frames: Vec<serde_json::Value> = score
            .measures
            .iter()
            .enumerate()
            .filter_map(|(m, i)| i.frame_after.map(|h| serde_json::json!([m, h])))
            .collect();
        let j = serde_json::json!({ "line": user(false), "page": user(true), "frames": frames });
        let _ = write!(
            misc,
            "<miscellaneous-field name=\"scoreart-breaks\">{}</miscellaneous-field>",
            esc(&j.to_string())
        );
    }
    // Section breaks, spacers and the creation date (MusicXML has no place for them).
    let sections: Vec<serde_json::Value> = score
        .measures
        .iter()
        .enumerate()
        .filter_map(|(m, i)| {
            i.section.map(|s| {
                serde_json::json!({ "measure": m, "pause": s.pause, "long_names": s.long_names, "restart_numbers": s.restart_numbers })
            })
        })
        .collect();
    let mut spacers: Vec<serde_json::Value> = Vec::new();
    for (pi, p) in score.parts.iter().enumerate() {
        for (m, pm) in p.measures.iter().enumerate() {
            for (si, sm) in pm.staves.iter().enumerate() {
                if sm.spacer_up.is_some() || sm.spacer_down.is_some() || sm.spacer_fixed.is_some() {
                    spacers.push(serde_json::json!({ "part": pi, "staff": si, "measure": m, "up": sm.spacer_up, "down": sm.spacer_down, "fixed": sm.spacer_fixed }));
                }
            }
        }
    }
    // Staves hidden where empty, and how the chord symbols sound (when not the default).
    let parts_extra: Vec<serde_json::Value> = score
        .parts
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            !p.hide_empty.is_empty()
                || p.harmony != scoreart_model::HarmonySound::default()
                || p.measures.iter().any(|m| m.instrument_change.as_ref().is_some_and(|c| !c.abbreviation.is_empty()))
        })
        .map(|(pi, p)| {
            // Short names of instrument changes ("Fl."): MusicXML has no place for them.
            let changes: Vec<serde_json::Value> = p
                .measures
                .iter()
                .enumerate()
                .filter_map(|(m, pm)| {
                    pm.instrument_change
                        .as_ref()
                        .filter(|c| !c.abbreviation.is_empty())
                        .map(|c| serde_json::json!([m, c.abbreviation]))
                })
                .collect();
            serde_json::json!({
                "part": pi,
                "hide_empty": p.hide_empty,
                "harmony": { "play": p.harmony.play, "program": p.harmony.program, "volume": p.harmony.volume },
                "change_abbreviations": changes,
            })
        })
        .collect();
    // Dynamics and tempo marks that are heard but not shown.
    let mut hidden: Vec<serde_json::Value> = score
        .measures
        .iter()
        .enumerate()
        .filter(|(_, i)| i.tempo_hidden)
        .map(|(m, _)| serde_json::json!({ "tempo": m }))
        .collect();
    for (pi, p) in score.parts.iter().enumerate() {
        for (m, pm) in p.measures.iter().enumerate() {
            for (si, sm) in pm.staves.iter().enumerate() {
                for (vi, v) in sm.voices.iter().enumerate() {
                    for (ei, e) in v.events.iter().enumerate() {
                        if e.dynamic_hidden && e.dynamic.is_some() {
                            hidden.push(serde_json::json!({ "dynamic": [pi, si, vi, m, ei] }));
                        }
                        if e.text.is_some() && e.text_place.is_some_and(|p| p.free) {
                            hidden.push(serde_json::json!({ "free": [pi, si, vi, m, ei] }));
                        }
                    }
                }
            }
        }
    }
    for (name, v) in [
        ("scoreart-sections", sections),
        ("scoreart-spacers", spacers),
        ("scoreart-parts", parts_extra),
        ("scoreart-hidden", hidden),
    ] {
        if !v.is_empty() {
            let _ = write!(
                misc,
                "<miscellaneous-field name=\"{name}\">{}</miscellaneous-field>",
                esc(&serde_json::Value::Array(v).to_string())
            );
        }
    }
    if !score.meta.created.is_empty() {
        let _ = write!(
            misc,
            "<miscellaneous-field name=\"scoreart-created\">{}</miscellaneous-field>",
            esc(&score.meta.created)
        );
    }
    if !misc.is_empty() {
        let _ = writeln!(x, "    <miscellaneous>{misc}</miscellaneous>");
    }
    x.push_str("  </identification>\n");
    write_defaults(&mut x, &score.page);
    write_credits(&mut x, score);
    x.push_str("  <part-list>\n");
    for p in &score.parts {
        let _ = writeln!(x, "    <score-part id=\"{}\">", esc(&p.id));
        let _ = writeln!(x, "      <part-name>{}</part-name>", esc(&p.name));
        if !p.abbreviation.is_empty() {
            let _ = writeln!(
                x,
                "      <part-abbreviation>{}</part-abbreviation>",
                esc(&p.abbreviation)
            );
        }
        // The chosen sound library and preset travel as a virtual instrument.
        let virtual_instrument = if p.sound.library.is_empty() {
            String::new()
        } else {
            format!(
                "<virtual-instrument><virtual-library>{}</virtual-library><virtual-name>{}</virtual-name></virtual-instrument>",
                esc(&p.sound.library),
                esc(&p.sound.preset)
            )
        };
        let _ = writeln!(
            x,
            "      <score-instrument id=\"{}-I1\"><instrument-name>{}</instrument-name>{virtual_instrument}</score-instrument>",
            esc(&p.id),
            esc(&p.name)
        );
        let _ = writeln!(
            x,
            "      <midi-instrument id=\"{}-I1\"><midi-program>{}</midi-program><volume>{}</volume><pan>{:.1}</pan></midi-instrument>",
            esc(&p.id),
            u32::from(p.program) + 1,
            p.sound.volume.min(100),
            // MusicXML pans in degrees: -90 left … 90 right; one decimal reads back exactly.
            f64::from(p.sound.pan.clamp(-100, 100)) * 0.9
        );
        x.push_str("    </score-part>\n");
    }
    x.push_str("  </part-list>\n");

    for (pi, p) in score.parts.iter().enumerate() {
        let _ = writeln!(x, "  <part id=\"{}\">", esc(&p.id));
        let staves = p.staff_count();
        let lines = lines_of(score, pi);
        // Pitches tied into the next event, per (staff, voice), across barlines.
        let mut tied: HashMap<(usize, usize), Vec<Pitch>> = HashMap::new();
        for (mi, pm) in p.measures.iter().enumerate() {
            let info = score.measures.get(mi).cloned().unwrap_or_default();
            let prev_info = mi.checked_sub(1).and_then(|i| score.measures.get(i));
            let next_info = score.measures.get(mi + 1);
            let len = score.measure_ticks(mi);
            let _ = writeln!(
                x,
                "    <measure number=\"{}\"{}>",
                if restarts {
                    score.measure_number(mi)
                } else {
                    mi + 1
                },
                if info.uncounted { " implicit=\"yes\"" } else { "" }
            );
            // A new system or page: the user's break after the previous measure, or where the
            // layout starts one.
            let laid = starts.iter().find(|(m, _)| *m == mi && mi > 0).map(|s| s.1);
            let user = prev_info
                .filter(|p| p.system_break || p.page_break || p.section.is_some())
                .map(|p| p.page_break);
            if let Some(page) = match (laid, user) {
                (Some(a), Some(b)) => Some(a || b),
                (a, b) => a.or(b),
            } {
                let _ = writeln!(
                    x,
                    "      <print {}=\"yes\"/>",
                    if page { "new-page" } else { "new-system" }
                );
            }
            // Left barline: forward repeat and the start of a volta.
            let volta_start = info.volta.filter(|v| prev_info.and_then(|p| p.volta) != Some(*v));
            if info.repeat_start || volta_start.is_some() {
                x.push_str("      <barline location=\"left\">");
                if info.repeat_start {
                    x.push_str("<bar-style>heavy-light</bar-style>");
                }
                if let Some(v) = volta_start {
                    let label = info.volta_text.clone().unwrap_or_else(|| format!("{v}."));
                    let _ = write!(
                        x,
                        "<ending number=\"{v}\" type=\"start\">{}</ending>",
                        esc(&label)
                    );
                }
                if info.repeat_start {
                    x.push_str("<repeat direction=\"forward\"/>");
                }
                x.push_str("</barline>\n");
            }
            // Attributes on the first measure and on changes.
            let clef_changes: Vec<(usize, Clef)> = pm
                .staves
                .iter()
                .enumerate()
                .filter_map(|(s, sm)| sm.clef.map(|c| (s, c)))
                .collect();
            let prev_pm = mi.checked_sub(1).and_then(|i| p.measures.get(i));
            let repeat_changes: Vec<(usize, bool)> = pm
                .staves
                .iter()
                .enumerate()
                .filter_map(|(s, sm)| {
                    let before = prev_pm
                        .and_then(|q| q.staves.get(s))
                        .is_some_and(|q| q.measure_repeat);
                    (sm.measure_repeat != before).then_some((s, sm.measure_repeat))
                })
                .collect();
            if mi == 0
                || info.key.is_some()
                || info.time.is_some()
                || !clef_changes.is_empty()
                || !repeat_changes.is_empty()
            {
                x.push_str("      <attributes>");
                if mi == 0 {
                    let _ = write!(x, "<divisions>{div}</divisions>");
                }
                if info.key.is_some() {
                    // A transposing instrument is written in its own key.
                    let k = score.part_key_at(pi, mi);
                    let _ = write!(x, "<key><fifths>{}</fifths></key>", k.fifths);
                }
                if let Some(t) = info.time {
                    let sym = match t.symbol {
                        TimeSymbol::Common => " symbol=\"common\"",
                        TimeSymbol::Cut => " symbol=\"cut\"",
                        TimeSymbol::Normal => "",
                    };
                    let _ = write!(
                        x,
                        "<time{sym}><beats>{}</beats><beat-type>{}</beat-type></time>",
                        t.beats, t.beat_type
                    );
                }
                if mi == 0 {
                    if staves > 1 {
                        let _ = write!(x, "<staves>{staves}</staves>");
                    }
                    for (s, c) in p.clefs.iter().enumerate() {
                        x.push_str(&clef_xml(*c, (staves > 1).then_some(s)));
                    }
                    // Hidden staves still play but are not printed.
                    for s in (0..staves).filter(|s| !p.staff_visible(*s) || p.staff_small(*s)) {
                        let _ = write!(
                            x,
                            "<staff-details number=\"{}\"{}>{}</staff-details>",
                            s + 1,
                            if p.staff_visible(s) {
                                ""
                            } else {
                                " print-object=\"no\""
                            },
                            if p.staff_small(s) {
                                "<staff-size>70</staff-size>"
                            } else {
                                ""
                            }
                        );
                    }
                    if !p.transpose.is_none() {
                        // Whole octaves apart, as the standard writes them (a tenor saxophone:
                        // a major second and an octave down).
                        let (c, d) = (i32::from(p.transpose.chromatic), i32::from(p.transpose.diatonic));
                        let oct = c / 12;
                        let octave = if oct != 0 {
                            format!("<octave-change>{oct}</octave-change>")
                        } else {
                            String::new()
                        };
                        let _ = write!(
                            x,
                            "<transpose><diatonic>{}</diatonic><chromatic>{}</chromatic>{octave}</transpose>",
                            d - 7 * oct,
                            c - 12 * oct
                        );
                    }
                } else {
                    for (s, c) in &clef_changes {
                        x.push_str(&clef_xml(*c, (staves > 1).then_some(*s)));
                    }
                }
                for (s, on) in &repeat_changes {
                    let num = if staves > 1 {
                        format!(" number=\"{}\"", s + 1)
                    } else {
                        String::new()
                    };
                    let ty = if *on { "start" } else { "stop" };
                    let _ = write!(
                        x,
                        "<measure-style{num}><measure-repeat type=\"{ty}\">1</measure-repeat></measure-style>"
                    );
                }
                x.push_str("</attributes>\n");
            }
            if pi == 0 {
                write_measure_directions(&mut x, &info, score.tempo_at(mi));
            }
            if let Some(ch) = &pm.instrument_change {
                let _ = writeln!(
                    x,
                    "      <direction placement=\"above\"><direction-type><words>To {}</words></direction-type><sound><midi-instrument id=\"{}-I1\"><midi-program>{}</midi-program></midi-instrument></sound></direction>",
                    esc(&ch.name),
                    esc(&p.id),
                    u32::from(ch.program) + 1
                );
            }
            let mut first_block = true;
            for (s, sm) in pm.staves.iter().enumerate() {
                for (v, voice) in sm.voices.iter().enumerate() {
                    if !first_block {
                        let _ = writeln!(x, "      <backup><duration>{}</duration></backup>", per_tick(len));
                    }
                    first_block = false;
                    let number = s * 4 + v + 1;
                    let staff_no = (staves > 1).then_some(s + 1);
                    for (e, on) in voice.events.iter().zip(voice.onsets()) {
                        let key = (s, v, mi, on);
                        let mut starts = lines.starts.get(&key).cloned().unwrap_or_default();
                        let mut stops = lines.stops.get(&key).cloned().unwrap_or_default();
                        // One pedal released and the next pressed on this note: a pedal change
                        // (a start and a stop on one note cannot tell which pedal they belong to).
                        let pedal = |l: &Vec<(&Spanner, usize)>| {
                            l.iter().position(|(sp, _)| sp.kind == SpannerKind::Pedal)
                        };
                        if let (Some(a), Some(b)) = (pedal(&starts), pedal(&stops))
                            && starts.get(a).map(|x| x.0) != stops.get(b).map(|x| x.0)
                        {
                            starts.remove(a);
                            stops.remove(b);
                            direction_in(
                                &mut x,
                                "below",
                                "<pedal type=\"change\" line=\"no\"/>",
                                Some(number),
                                staff_no,
                                "",
                            );
                        }
                        for (sp, n) in starts.iter().filter(|(sp, _)| !on_note(sp.kind)) {
                            line_start_direction(&mut x, sp, *n, Some(number), staff_no);
                        }
                        let tie_stops = tied.remove(&(s, v)).unwrap_or_default();
                        write_event(
                            &mut x,
                            e,
                            per_tick(e.ticks()),
                            number,
                            staff_no,
                            &tie_stops,
                            &starts,
                            &stops,
                        );
                        for (sp, n) in stops.iter().filter(|(sp, _)| !on_note(sp.kind)) {
                            line_stop_direction(&mut x, sp, *n, Some(number), staff_no);
                        }
                        let tie_starts: Vec<_> =
                            e.notes().iter().filter(|n| n.tie).map(|n| n.pitch).collect();
                        if !tie_starts.is_empty() {
                            tied.insert((s, v), tie_starts);
                        }
                    }
                }
            }
            if pi == 0 {
                for j in info.jumps.iter().filter(|j| j.at_end()) {
                    if let Some((t, sound)) = jump_words(*j) {
                        let (placement, rel) = place_attrs(info.jump_place);
                        let _ = writeln!(
                            x,
                            "      <direction placement=\"{placement}\"><direction-type><words font-style=\"italic\"{rel}>{t}</words></direction-type><sound{sound}/></direction>"
                        );
                    }
                }
            }
            // Right barline: style, end of a volta, backward repeat.
            let volta_end = info.volta.filter(|v| next_info.and_then(|n| n.volta) != Some(*v));
            let style = match info.barline {
                Barline::Regular => None,
                Barline::Double => Some("light-light"),
                Barline::Final | Barline::RepeatEnd => Some("light-heavy"),
                Barline::Hidden => Some("none"),
            };
            if style.is_some() || volta_end.is_some() {
                x.push_str("      <barline location=\"right\">");
                if let Some(st) = style {
                    let _ = write!(x, "<bar-style>{st}</bar-style>");
                }
                if let Some(v) = volta_end {
                    // A closing hook unless it's a last ending that runs on.
                    let ty = if info.barline == Barline::RepeatEnd || v == 1 {
                        "stop"
                    } else {
                        "discontinue"
                    };
                    let _ = write!(x, "<ending number=\"{v}\" type=\"{ty}\"/>");
                }
                if info.barline == Barline::RepeatEnd {
                    x.push_str("<repeat direction=\"backward\"/>");
                }
                x.push_str("</barline>\n");
            }
            x.push_str("    </measure>\n");
        }
        x.push_str("  </part>\n");
    }
    x.push_str("</score-partwise>\n");
    x
}

/// `relative-x`/`relative-y` (tenths, y up) and the placement of a moved text.
/// `justify` and `valign` of a placed staff text, when not left on the baseline.
fn words_align(p: Placement) -> String {
    use scoreart_model::{HAlign, VAlign};
    let mut a = String::new();
    match p.halign {
        HAlign::Left => {}
        HAlign::Center => a.push_str(" justify=\"center\""),
        HAlign::Right => a.push_str(" justify=\"right\""),
    }
    match p.valign {
        VAlign::Baseline => {}
        VAlign::Top => a.push_str(" valign=\"top\""),
        VAlign::Middle => a.push_str(" valign=\"middle\""),
        VAlign::Bottom => a.push_str(" valign=\"bottom\""),
    }
    a
}

fn place_attrs(p: Option<Placement>) -> (&'static str, String) {
    match p {
        Some(p) => (
            if p.below { "below" } else { "above" },
            format!(" relative-x=\"{}\" relative-y=\"{}\"", p.dx, -p.dy),
        ),
        None => ("above", String::new()),
    }
}

fn write_measure_directions(x: &mut String, info: &MeasureInfo, effective_tempo: f64) {
    if let Some(r) = &info.rehearsal {
        let (placement, rel) = place_attrs(info.rehearsal_place);
        direction(
            x,
            placement,
            &format!("<rehearsal enclosure=\"square\"{rel}>{}</rehearsal>", esc(r)),
            None,
            "",
        );
    }
    for j in info.jumps.iter().filter(|j| !j.at_end()) {
        let (placement, rel) = place_attrs(info.marker_place);
        let body = match j {
            Jump::Segno => format!("<segno{rel}/>"),
            Jump::Coda => format!("<coda{rel}/>"),
            _ => format!("<coda smufl=\"codaSquare\"{rel}/>"),
        };
        direction(x, placement, &body, None, "");
    }
    if info.tempo.is_some() || info.tempo_text.is_some() {
        let mut body = String::new();
        if let Some(t) = &info.tempo_text {
            let _ = write!(
                body,
                "<words font-weight=\"bold\">{}</words></direction-type><direction-type>",
                esc(t)
            );
        }
        if let Some(t) = info.tempo {
            let (unit, dotted) = t.unit.parts();
            let _ = write!(
                body,
                "<metronome><beat-unit>{unit}</beat-unit>{}<per-minute>{}</per-minute></metronome>",
                if dotted { "<beat-unit-dot/>" } else { "" },
                t.bpm
            );
        } else if body.ends_with("<direction-type>") {
            body.truncate(body.len() - "</direction-type><direction-type>".len());
        }
        // A tempo word alone still carries the tempo in effect, so readers know it is a tempo mark.
        let sound = format!(
            "<sound tempo=\"{}\"/>",
            fmt_tempo(info.tempo.map_or(effective_tempo, |t| t.quarter_bpm()))
        );
        let _ = writeln!(
            x,
            "      <direction placement=\"above\"><direction-type>{body}</direction-type>{sound}</direction>"
        );
    }
    if let Some(text) = &info.text {
        direction(
            x,
            "above",
            &format!("<words font-weight=\"bold\">{}</words>", esc(text)),
            None,
            " system=\"only-top\"",
        );
    }
}

/// A tempo in quarter notes per minute, without needless decimals.
fn fmt_tempo(q: f64) -> String {
    let r = (q * 100.0).round() / 100.0;
    if r.fract() == 0.0 {
        format!("{r:.0}")
    } else {
        format!("{r}")
    }
}

/// The texts of the title page as MusicXML credits on page 1 (title, subtitle, composer,
/// lyricist, copyright), placed and sized as ScoreArt draws them, so other programs show them
/// alike. Positions are in tenths from the lower left of the page.
fn write_credits(x: &mut String, score: &Score) {
    let f = score.page.clamped();
    let t = |mm: f32| mm / f.staff_space_mm * 10.0;
    let (pw, ph) = (t(f.width_mm), t(f.height_mm));
    let [mt, mb, ml, mr] = f.margins_mm(1).map(t);
    let m = &score.meta;
    let st = |k: scoreart_model::TextKind| score.text_styles.get(k);
    // Font size in points → tenths (1 pt = 0.3528 mm).
    let pt = |size: f32| size * 0.3528 / f.staff_space_mm * 10.0;
    let x_of = |a: scoreart_model::TextAlign| match a {
        scoreart_model::TextAlign::Left => (ml, "left"),
        scoreart_model::TextAlign::Center => (pw / 2.0, "center"),
        scoreart_model::TextAlign::Right => (pw - mr, "right"),
    };
    let mut credit = |ty: &str, text: &str, k: scoreart_model::TextKind, y: f32, valign: &str| {
        if text.trim().is_empty() {
            return;
        }
        let s = st(k);
        let (cx, justify) = x_of(s.align);
        let weight = if s.bold { " font-weight=\"bold\"" } else { "" };
        let italic = if s.italic { " font-style=\"italic\"" } else { "" };
        let family = if s.font == scoreart_model::TextFont::Serif {
            "serif"
        } else {
            "sans-serif"
        };
        let _ = writeln!(
            x,
            "  <credit page=\"1\"><credit-type>{ty}</credit-type><credit-words default-x=\"{cx:.2}\" default-y=\"{y:.2}\" justify=\"{justify}\" valign=\"{valign}\" font-family=\"{family}\" font-size=\"{:.1}\"{weight}{italic}>{}</credit-words></credit>",
            s.size,
            esc(text)
        );
    };
    let mut y = ph - mt;
    credit("title", &m.title, scoreart_model::TextKind::Title, y, "top");
    if !m.title.is_empty() {
        y -= pt(st(scoreart_model::TextKind::Title).size) * 1.3;
    }
    credit(
        "subtitle",
        &m.subtitle,
        scoreart_model::TextKind::Subtitle,
        y,
        "top",
    );
    if !m.subtitle.is_empty() {
        y -= pt(st(scoreart_model::TextKind::Subtitle).size) * 1.3;
    }
    let y_names = y - pt(st(scoreart_model::TextKind::Composer).size) * 1.2;
    credit(
        "composer",
        &m.composer,
        scoreart_model::TextKind::Composer,
        y_names,
        "bottom",
    );
    credit(
        "lyricist",
        &m.lyricist,
        scoreart_model::TextKind::Lyricist,
        y_names,
        "bottom",
    );
    credit(
        "rights",
        &m.copyright,
        scoreart_model::TextKind::Copyright,
        mb * 0.5,
        "bottom",
    );
}

fn mark_xml(a: scoreart_model::Articulation) -> String {
    let d = a.def();
    match d.xml_attr {
        Some(("value", v)) => format!("<{}>{v}</{}>", d.xml_name, d.xml_name),
        Some((k, v)) => format!("<{} {k}=\"{v}\"/>", d.xml_name),
        None => format!("<{}/>", d.xml_name),
    }
}

fn accidental_name(a: Accidental) -> &'static str {
    match a {
        Accidental::DoubleFlat => "flat-flat",
        Accidental::Flat => "flat",
        Accidental::Natural => "natural",
        Accidental::Sharp => "sharp",
        Accidental::DoubleSharp => "double-sharp",
    }
}

#[allow(clippy::too_many_arguments)]
fn write_event(
    x: &mut String,
    e: &Event,
    dur: u64,
    voice: usize,
    staff: Option<usize>,
    tie_stops: &[Pitch],
    starts: &[(&Spanner, usize)],
    stops: &[(&Spanner, usize)],
) {
    if let Some(d) = e.dynamic {
        let rel = e
            .dynamic_place
            .map(|p| format!(" relative-x=\"{}\" relative-y=\"{}\"", p.dx, -p.dy))
            .unwrap_or_default();
        let body = if STANDARD_DYNAMICS.contains(&d.id()) {
            format!("<dynamics{rel}><{}/></dynamics>", d.id())
        } else {
            format!(
                "<dynamics{rel}><other-dynamics>{}</other-dynamics></dynamics>",
                d.id()
            )
        };
        let side = if e.dynamic_place.is_some_and(|p| !p.below) {
            "above"
        } else {
            "below"
        };
        direction_in(x, side, &body, Some(voice), staff, "");
    }
    if let Some(t) = &e.text {
        let (placement, rel) = place_attrs(e.text_place);
        direction_in(
            x,
            placement,
            &format!(
                "<words font-style=\"italic\"{size}{rel}{align}>{}</words>",
                esc(t),
                size = e
                    .text_size
                    .map(|z| format!(" font-size=\"{z}\""))
                    .unwrap_or_default(),
                align = e.text_place.map(words_align).unwrap_or_default()
            ),
            Some(voice),
            staff,
            "",
        );
    }
    if let Some(c) = &e.chord_symbol {
        harmony(x, c, staff, e.chord_place);
    }
    let staff_el = staff.map(|s| format!("<staff>{s}</staff>")).unwrap_or_default();
    // Grace notes come first; graces after the note follow it (taking time from it).
    let graces = |x: &mut String, after: bool| {
        for g in e.grace.iter().filter(|g| g.after == after) {
            for (i, p) in g.pitches.iter().enumerate() {
                let slash = if g.slash { " slash=\"yes\"" } else { "" };
                let steal = if after { " steal-time-previous=\"10\"" } else { "" };
                let chord = if i > 0 { "<chord/>" } else { "" };
                let _ = write!(
                    x,
                    "      <note><grace{slash}{steal}/>{chord}<pitch><step>{}</step>",
                    p.step.letter()
                );
                if p.alter != 0 {
                    let _ = write!(x, "<alter>{}</alter>", p.alter);
                }
                let _ = writeln!(
                    x,
                    "<octave>{}</octave></pitch><voice>{voice}</voice><type>{}</type>{staff_el}</note>",
                    p.octave,
                    g.value.xml_name()
                );
            }
        }
    };
    graces(x, false);
    let note_lines = |first: bool| -> String {
        let mut n = String::new();
        if !first {
            return n;
        }
        for (sp, num) in stops {
            match sp.kind {
                SpannerKind::Slur => {
                    let _ = write!(n, "<slur type=\"stop\" number=\"{num}\"/>");
                }
                SpannerKind::Glissando => {
                    let _ = write!(
                        n,
                        "<glissando type=\"stop\" number=\"{num}\" line-type=\"solid\"/>"
                    );
                }
                SpannerKind::WavyGlissando => {
                    let _ = write!(
                        n,
                        "<glissando type=\"stop\" number=\"{num}\" line-type=\"wavy\"/>"
                    );
                }
                _ => {}
            }
        }
        for (sp, num) in starts {
            match sp.kind {
                SpannerKind::Slur => {
                    let _ = write!(n, "<slur type=\"start\" number=\"{num}\"{}/>", rel_y(sp));
                }
                SpannerKind::Glissando => {
                    let _ = write!(
                        n,
                        "<glissando type=\"start\" number=\"{num}\" line-type=\"solid\"{}/>",
                        rel_y(sp)
                    );
                }
                SpannerKind::WavyGlissando => {
                    let _ = write!(
                        n,
                        "<glissando type=\"start\" number=\"{num}\" line-type=\"wavy\"{}/>",
                        rel_y(sp)
                    );
                }
                _ => {}
            }
        }
        n
    };
    let ornaments = |first: bool| -> String {
        let mut o = String::new();
        if first {
            for a in e
                .articulations
                .iter()
                .filter(|a| a.def().xml == XmlGroup::Ornaments)
            {
                o.push_str(&mark_xml(*a));
            }
            for (sp, num) in starts {
                match sp.kind {
                    SpannerKind::TrillLine => {
                        let _ = write!(
                            o,
                            "<trill-mark/><wavy-line type=\"start\" number=\"{num}\"{}/>",
                            rel_y(sp)
                        );
                    }
                    SpannerKind::Vibrato => {
                        let _ = write!(
                            o,
                            "<wavy-line type=\"start\" number=\"{num}\" smufl=\"wiggleVibrato\"{}/>",
                            rel_y(sp)
                        );
                    }
                    _ => {}
                }
            }
            for (sp, num) in stops {
                if matches!(sp.kind, SpannerKind::TrillLine | SpannerKind::Vibrato) {
                    let _ = write!(o, "<wavy-line type=\"stop\" number=\"{num}\"/>");
                }
            }
            match e.tremolo {
                Tremolo::None => {}
                Tremolo::Strokes(n) => {
                    let _ = write!(o, "<tremolo type=\"single\">{}</tremolo>", n.clamp(1, 4));
                }
                Tremolo::Buzz => o.push_str("<tremolo type=\"unmeasured\">0</tremolo>"),
            }
        }
        o
    };
    let tail = |x: &mut String, note: Option<&scoreart_model::Note>, tie: bool, stop: bool, first: bool| {
        let _ = write!(
            x,
            "<voice>{voice}</voice><type>{}</type>",
            e.duration.value.xml_name()
        );
        for _ in 0..e.duration.dots {
            x.push_str("<dot/>");
        }
        if let Some(n) = note
            && let Some(a) = n.forced
        {
            let _ = write!(
                x,
                "<accidental cautionary=\"yes\">{}</accidental>",
                accidental_name(a)
            );
        }
        if let Some(t) = e.duration.tuplet {
            let _ = write!(
                x,
                "<time-modification><actual-notes>{}</actual-notes><normal-notes>{}</normal-notes></time-modification>",
                t.actual, t.normal
            );
        }
        if let Some(n) = note
            && (n.head != scoreart_model::NoteHead::Normal || n.paren)
        {
            let paren = if n.paren { " parentheses=\"yes\"" } else { "" };
            let _ = write!(x, "<notehead{paren}>{}</notehead>", n.head.id());
        }
        x.push_str(&staff_el);
        let mut notations = String::new();
        if stop {
            notations.push_str("<tied type=\"stop\"/>");
        }
        if tie {
            notations.push_str("<tied type=\"start\"/>");
        }
        notations.push_str(&note_lines(first));
        let orn = ornaments(first);
        if !orn.is_empty() {
            let _ = write!(notations, "<ornaments>{orn}</ornaments>");
        }
        let mut tech = String::new();
        if first {
            for a in e
                .articulations
                .iter()
                .filter(|a| a.def().xml == XmlGroup::Technical)
            {
                tech.push_str(&mark_xml(*a));
            }
        }
        if let Some(f) = note.and_then(|n| n.fingering.as_ref()) {
            let _ = write!(tech, "<fingering>{}</fingering>", esc(f));
        }
        if !tech.is_empty() {
            let _ = write!(notations, "<technical>{tech}</technical>");
        }
        if first {
            let arts: String = e
                .articulations
                .iter()
                .filter(|a| a.def().xml == XmlGroup::Articulations)
                .map(|a| mark_xml(*a))
                .collect();
            if !arts.is_empty() {
                let _ = write!(notations, "<articulations>{arts}</articulations>");
            }
            for a in e.articulations.iter().filter(|a| a.is_fermata()) {
                let shape = a.def().xml_name;
                if shape == "normal" {
                    notations.push_str("<fermata type=\"upright\"/>");
                } else {
                    let _ = write!(notations, "<fermata type=\"upright\">{shape}</fermata>");
                }
            }
        }
        match e.arpeggio {
            Arpeggio::None => {}
            Arpeggio::Normal => notations.push_str("<arpeggiate/>"),
            Arpeggio::Up => notations.push_str("<arpeggiate direction=\"up\"/>"),
            Arpeggio::Down => notations.push_str("<arpeggiate direction=\"down\"/>"),
            Arpeggio::Bracket => notations.push_str("<non-arpeggiate type=\"bottom\"/>"),
        }
        if !notations.is_empty() {
            let _ = write!(x, "<notations>{notations}</notations>");
        }
        if first {
            for (v, l) in e.lyrics.iter().enumerate().filter(|(_, l)| !l.is_empty()) {
                // A trailing hyphen joins the syllable to the next one.
                let (text, syllabic) = match l.strip_suffix('-') {
                    Some(t) if !t.is_empty() => (t, "begin"),
                    _ => (l.as_str(), "single"),
                };
                let _ = write!(
                    x,
                    "<lyric number=\"{}\"><syllabic>{syllabic}</syllabic><text>{}</text></lyric>",
                    v + 1,
                    esc(text)
                );
            }
        }
    };
    match &e.kind {
        EventKind::Rest => {
            let _ = write!(x, "      <note><rest/><duration>{dur}</duration>");
            tail(x, None, false, false, true);
            x.push_str("</note>\n");
        }
        EventKind::Chord(notes) => {
            for (i, n) in notes.iter().enumerate() {
                x.push_str("      <note>");
                if i > 0 {
                    x.push_str("<chord/>");
                }
                let _ = write!(x, "<pitch><step>{}</step>", n.pitch.step.letter());
                if n.pitch.alter != 0 {
                    let _ = write!(x, "<alter>{}</alter>", n.pitch.alter);
                }
                let _ = write!(
                    x,
                    "<octave>{}</octave></pitch><duration>{dur}</duration>",
                    n.pitch.octave
                );
                let stop = tie_stops.contains(&n.pitch);
                if stop {
                    x.push_str("<tie type=\"stop\"/>");
                }
                if n.tie {
                    x.push_str("<tie type=\"start\"/>");
                }
                tail(x, Some(n), n.tie, stop, i == 0);
                x.push_str("</note>\n");
            }
            graces(x, true);
        }
    }
}

/// Page size, margins and distances as `<defaults>` (lengths in tenths of a staff space).
fn write_defaults(x: &mut String, f: &PageFormat) {
    let f = f.clamped();
    let t = |mm: f32| mm / f.staff_space_mm * 10.0;
    let _ = writeln!(x, "  <defaults>");
    let _ = writeln!(
        x,
        "    <scaling><millimeters>{:.4}</millimeters><tenths>40</tenths></scaling>",
        f.staff_space_mm * 4.0
    );
    let margins = |ty: &str, [top, bottom, left, right]: [f32; 4]| {
        format!(
            "<page-margins type=\"{ty}\"><left-margin>{:.4}</left-margin><right-margin>{:.4}</right-margin><top-margin>{:.4}</top-margin><bottom-margin>{:.4}</bottom-margin></page-margins>",
            t(left),
            t(right),
            t(top),
            t(bottom)
        )
    };
    // Two-sided: odd and even pages each with their margins (as MuseScore writes them).
    let page_margins = if f.two_sided {
        margins("even", f.margins_mm(2)) + &margins("odd", f.margins_mm(1))
    } else {
        margins("both", f.margins_mm(1))
    };
    let _ = writeln!(
        x,
        "    <page-layout><page-height>{:.4}</page-height><page-width>{:.4}</page-width>{page_margins}</page-layout>",
        t(f.height_mm),
        t(f.width_mm),
    );
    let _ = writeln!(
        x,
        "    <system-layout><system-margins><left-margin>0</left-margin><right-margin>0</right-margin></system-margins><system-distance>{:.1}</system-distance><top-system-distance>{:.1}</top-system-distance></system-layout>",
        f.system_gap * 10.0,
        f.music_top * 10.0
    );
    let _ = writeln!(
        x,
        "    <staff-layout><staff-distance>{:.1}</staff-distance></staff-layout>",
        f.staff_gap * 10.0
    );
    let _ = writeln!(
        x,
        "    <appearance><other-appearance type=\"scoreart-part-distance\">{:.1}</other-appearance><other-appearance type=\"scoreart-note-spacing\">{:.3}</other-appearance></appearance>",
        f.part_gap * 10.0,
        f.spacing
    );
    let _ = writeln!(x, "  </defaults>");
}
