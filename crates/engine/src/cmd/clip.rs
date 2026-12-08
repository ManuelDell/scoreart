//! Copy, cut and paste: a note, a range of notes or a range of measures of one staff, with
//! everything on them (lyrics, chord symbols, dynamics, articulations …) and the lines that lie
//! inside. Pasting writes it from the selected position on, replacing what is there, as note
//! input in overwrite mode does (notes running over a barline are split and tied).

use serde_json::{Value, json};

use scoreart_model::edit::{EventRef, Pos};
use scoreart_model::{Anchor, Event, EventKind, Spanner};

use super::{CommandSpec, always};
use crate::{Error, Result, Selection, Session};

/// What was copied: per voice, its events with their start (ticks from the start of the clip).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Clip {
    voices: Vec<Vec<(u64, Event)>>,
    /// Lines inside: (kind, voice, start, end in ticks from the start, dy, spread).
    lines: Vec<(scoreart_model::SpannerKind, usize, u64, u64, i16, u8)>,
    /// Whole measures were copied (pasting them starts at a measure).
    measures: bool,
}

impl Clip {
    pub fn is_empty(&self) -> bool {
        self.voices.iter().all(|v| v.is_empty())
    }
}

/// Ticks from the start of the score to the start of `m`.
fn offset(s: &Session, m: usize) -> u64 {
    (0..m).map(|i| u64::from(s.score.measure_ticks(i))).sum()
}

/// The position `ticks` after the start of measure `m` (None past the end of the score).
fn pos_at(s: &Session, part: usize, staff: usize, voice: usize, m: usize, ticks: u64) -> Option<Pos> {
    let mut left = ticks;
    let mut mi = m;
    while mi < s.score.measures.len() {
        let len = u64::from(s.score.measure_ticks(mi));
        if left < len {
            return Some(Pos {
                part,
                staff,
                voice,
                measure: mi,
                tick: left as u32,
            });
        }
        left -= len;
        mi += 1;
    }
    None
}

/// The selection as a clip, or why nothing can be copied.
fn copy(s: &Session) -> Result<Clip> {
    let Some((a, b)) = s.selected_range() else {
        return Err(Error::Param("select notes or measures first".into()));
    };
    let measures = matches!(s.selection, Some(Selection::Measures { .. }));
    let (part, staff) = (a.part, a.staff);
    let start_m = a.measure;
    // Where the clip starts: the measure (for measures) or the first event.
    let start_tick = if measures {
        0
    } else {
        s.score
            .voice(part, staff, a.measure, a.voice)
            .and_then(|v| v.onsets().get(a.index).copied())
            .unwrap_or(0)
    };
    let base = offset(s, start_m) + u64::from(start_tick);
    let mut clip = Clip {
        measures,
        ..Clip::default()
    };
    // Measures: every voice of the staff; a note range: its voice from a to b.
    let voices: Vec<usize> = if measures {
        let n = (a.measure..=b.measure)
            .filter_map(|m| s.score.staff_measure(part, staff, m))
            .map(|sm| sm.voices.len())
            .max()
            .unwrap_or(1);
        (0..n).collect()
    } else {
        vec![a.voice]
    };
    let mut end_abs = base;
    for &v in &voices {
        let mut evs = Vec::new();
        for m in a.measure..=b.measure {
            let Some(voice) = s.score.voice(part, staff, m, v) else {
                continue;
            };
            let m0 = offset(s, m);
            for (i, (e, on)) in voice.events.iter().zip(voice.onsets()).enumerate() {
                if !measures && ((m == a.measure && i < a.index) || (m == b.measure && i > b.index)) {
                    continue;
                }
                let abs = m0 + u64::from(on);
                end_abs = end_abs.max(abs + u64::from(e.ticks()));
                evs.push((abs - base, e.clone()));
            }
        }
        // The copied voice keeps its place among the voices (an empty one stays empty).
        clip.voices.push(evs);
    }
    if measures {
        end_abs = end_abs.max(offset(s, b.measure + 1));
    }
    // Lines with both ends inside.
    for sp in s
        .score
        .spanners
        .iter()
        .filter(|sp| sp.part == part && sp.staff == staff)
    {
        let at = |x: Anchor| offset(s, x.measure) + u64::from(x.tick);
        let (s0, s1) = (at(sp.start), at(sp.end));
        if s0 >= base && s1 < end_abs.max(base + 1) && voices.contains(&sp.voice) {
            let vi = voices.iter().position(|v| *v == sp.voice).unwrap_or(0);
            clip.lines
                .push((sp.kind, vi, s0 - base, s1 - base, sp.dy, sp.spread));
        }
    }
    if clip.is_empty() {
        return Err(Error::Param("nothing to copy".into()));
    }
    Ok(clip)
}

/// Writes the clip from the selected position on.
fn paste(s: &mut Session) -> Result<Value> {
    let Some(clip) = s.clipboard.clone() else {
        return Err(Error::Param("nothing copied yet".into()));
    };
    let Some((a, _)) = s.selected_range() else {
        return Err(Error::Param("select where to paste first".into()));
    };
    let (part, staff) = (a.part, a.staff);
    // Measures go to the start of the selected measure; notes to the selected note.
    let tick0 = if clip.measures || matches!(s.selection, Some(Selection::Measures { .. })) {
        0
    } else {
        s.score
            .voice(part, staff, a.measure, a.voice)
            .and_then(|v| v.onsets().get(a.index).copied())
            .unwrap_or(0)
    };
    let first_voice = if clip.measures { 0 } else { a.voice };
    let total: u64 = clip
        .voices
        .iter()
        .flat_map(|v| v.iter().map(|(on, e)| on + u64::from(e.ticks())))
        .max()
        .unwrap_or(0);
    // Room at the end of the score: measures are appended as needed.
    let mut guard = 0;
    while pos_at(
        s,
        part,
        staff,
        0,
        a.measure,
        u64::from(tick0) + total.saturating_sub(1),
    )
    .is_none()
    {
        guard += 1;
        if guard > 512 {
            return Err(Error::Param("paste too long".into()));
        }
        let n = s.score.measures.len();
        s.score
            .insert_measures(n, 1)
            .map_err(|e| Error::Param(e.to_string()))?;
    }
    for (vi, evs) in clip.voices.iter().enumerate() {
        let voice = first_voice + vi;
        if voice >= scoreart_model::limits::MAX_VOICES {
            break;
        }
        for (on, e) in evs {
            let Some(pos) = pos_at(s, part, staff, voice, a.measure, u64::from(tick0) + on) else {
                break;
            };
            let kind = match &e.kind {
                EventKind::Chord(n) if !n.is_empty() => e.kind.clone(),
                _ => EventKind::Rest,
            };
            s.score
                .overwrite(pos, kind, e.duration)
                .map_err(|err| Error::Param(err.to_string()))?;
            // Everything on the event goes with it.
            if let Some(r) = pos.event(&s.score)
                && let Some(t) = s.score.event_mut(r)
            {
                let (kind, duration) = (t.kind.clone(), t.duration);
                *t = Event {
                    kind,
                    duration,
                    ..e.clone()
                };
            }
        }
    }
    // The lines inside, at their new place.
    for &(kind, vi, s0, s1, dy, spread) in &clip.lines {
        let voice = first_voice + vi;
        let anchor = |t: u64| {
            pos_at(s, part, staff, voice, a.measure, u64::from(tick0) + t).map(|p| Anchor {
                measure: p.measure,
                tick: p.tick,
            })
        };
        if let (Some(start), Some(end)) = (anchor(s0), anchor(s1)) {
            s.score.spanners.push(Spanner {
                kind,
                part,
                staff,
                voice,
                start,
                end,
                dy,
                spread,
            });
        }
    }
    s.score.normalize();
    // The pasted notes stay selected (their first one).
    if let Some(p) = pos_at(s, part, staff, first_voice, a.measure, u64::from(tick0))
        && let Some(r) = p.event(&s.score)
    {
        s.selection = Some(Selection::Event { ev: r, note: None });
        s.range_end = pos_at(
            s,
            part,
            staff,
            first_voice,
            a.measure,
            u64::from(tick0) + total.saturating_sub(1),
        )
        .and_then(|p| p.event(&s.score));
    }
    Ok(json!({ "ticks": total }))
}

fn has_selection(s: &Session) -> std::result::Result<(), String> {
    if s.selection.is_some() {
        Ok(())
    } else {
        Err("Select notes or measures first".into())
    }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "edit.copy",
            label: "Copy",
            menu: &["Edit"],
            shortcut: Some("Ctrl+C"),
            params: "",
            enabled: has_selection,
            run: |s, _| {
                let clip = copy(s)?;
                let n: usize = clip.voices.iter().map(Vec::len).sum();
                s.clipboard = Some(clip);
                Ok(json!({ "events": n }))
            },
            undoable: false,
        },
        CommandSpec {
            id: "edit.cut",
            label: "Cut",
            menu: &["Edit"],
            shortcut: Some("Ctrl+X"),
            params: "",
            enabled: has_selection,
            run: |s, _| {
                let clip = copy(s)?;
                s.clipboard = Some(clip);
                // What was copied becomes rests (the measures stay).
                let (a, b) = s
                    .selected_range()
                    .ok_or_else(|| Error::Param("nothing selected".into()))?;
                let mut r = Some(a);
                let mut guard = 0;
                let measures = matches!(s.selection, Some(Selection::Measures { .. }));
                let mut refs: Vec<EventRef> = Vec::new();
                if measures {
                    for m in a.measure..=b.measure {
                        let n = s
                            .score
                            .staff_measure(a.part, a.staff, m)
                            .map_or(0, |sm| sm.voices.len());
                        for v in 0..n {
                            let k = s.score.voice(a.part, a.staff, m, v).map_or(0, |x| x.events.len());
                            refs.extend((0..k).map(|i| EventRef {
                                part: a.part,
                                staff: a.staff,
                                voice: v,
                                measure: m,
                                index: i,
                            }));
                        }
                    }
                } else {
                    while let Some(x) = r {
                        guard += 1;
                        if guard > 100_000 {
                            break;
                        }
                        refs.push(x);
                        if x == b {
                            break;
                        }
                        r = s.score.next_event(x);
                    }
                }
                // From the back, so the references stay valid while rests merge.
                for x in refs.into_iter().rev() {
                    let _ = s.score.make_rest(x);
                }
                s.score.normalize();
                Ok(Value::Null)
            },
            undoable: true,
        },
        CommandSpec {
            id: "edit.paste",
            label: "Paste",
            menu: &["Edit"],
            shortcut: Some("Ctrl+V"),
            params: "",
            enabled: always,
            run: |s, _| paste(s),
            undoable: true,
        },
    ]
}
