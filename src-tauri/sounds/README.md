# Sounds

The cues played when a recording starts (`start.wav`), ends (`stop.wav`) and
is thrown away (`cancel.wav`). They are embedded into the executable with
`include_bytes!` (`src/sounds.rs`), so nothing is read from disk at run time,
and they play at 30% of their recorded volume (the samples are scaled once,
when a cue first plays).

The files come from [hex](https://github.com/anomalyco/hex), a similar voice
dictation app by another developer, released under the MIT license. They were
most likely made for that project; the credit is in both READMEs.
