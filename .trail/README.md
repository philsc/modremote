# .trail

Trail's setup for this repo. Trail keeps what coding sessions worked out, so
the next session starts from it instead of digging again.

- learnings/   ignored in this repo (see below)
- hook.cjs     what Claude Code runs at session start (`.claude/settings.json`).
               With trail installed it hands over to trail. Without it, it
               shows Claude what is in learnings/ and offers to set trail up.

Commit this folder and `.claude/settings.json` once. What `.trail/.gitignore`
lists stays on each machine.

This repo keeps no learnings. Save them on your own machine with
`trail note --personal`, which puts them in `~/.trail`. The root `.gitignore`
ignores `.trail/learnings/`, so don't commit or force-add anything there.
Without trail installed, `hook.cjs` has no learnings to show.
