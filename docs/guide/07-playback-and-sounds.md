# Playback and sounds

Press **Space** to play from the selected note; press it again (or `Esc`) to stop. A line
follows the music. With *Hear notes* on (*Home*), every note sounds as you write it.

ScoreArt plays what is written: dynamics and hairpins, accents and staccato, slurs, fermatas,
breath marks, repeats and jumps, ornaments and tremolos, tempo changes and swing. Each
instrument family plays in its own way, and each note gets a natural attack and release.
*Instruments → Sound optimization* switches this shaping off if you want plain notes.

## Chord symbols

Chord symbols sound too: each one from where it stands until the next one, as a bass note with
the chord above it — "C", "Am7", "F#/E", "Bbmaj7", "Dsus4", "G7(b9)", German "Hm" and the rest
of the usual spellings; "N.C." is silence. On the *Instruments* tab every instrument with chord
symbols has **Play chord symbols**, the **instrument** they sound with (piano, guitar, organ …)
and their **volume**, like MuseScore's chord-symbol channel. Scores from MuseScore keep the
instrument chosen there.

## The mixer

**Mixer** (`F10`) gives every instrument its own track: sound, volume, pan, mute, solo and a
level meter. *Room* adds reverb, *Human touch* a little natural unevenness. All of this is saved
with the score.

![The mixer](../images/mixer.png)

## Better sounds

The desktop app fetches **MuseScore General** (MIT licence, 215 MB) once on its first start, in
the background: from then on every instrument plays with it. Until it has arrived, and in the
browser, the built-in sounds play. Don't want it? Remove it in the mixer (✕) — it is not
fetched again. For other instruments, load a **sample library**:

- *Get free sounds…* downloads free libraries (orchestra, piano …) instrument by instrument or
  all at once. Each library's licence is shown first and must be accepted.
  It includes **MuseScore General**, the sound of MuseScore 3 (fetched directly by the desktop
  app; the browser version opens its download page).
- *Load sounds…* opens a SoundFont (`.sf2`) or SFZ library you already have.

![Accepting a library's licence before it is downloaded](../images/licence-dialog.png)

With a good library, the notation chooses the samples: staccato notes play staccato samples,
"pizz." plucks, "con sord." plays muted.

More: [Sounds and libraries](../sounds.md) · [How playback works](../playback.md)

## Audio export

*File → Export* writes **WAV** audio of the whole score, or a **zip with one WAV per
instrument** for mixing elsewhere.
