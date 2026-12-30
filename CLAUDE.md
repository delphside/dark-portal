# Dark Portal: the rules that are its own

@programme/CLAUDE.md

## Where the programme lives

- The generic rules, skills and agents are in the `programme/` submodule
  (`delphside/programme`), pinned at a commit of this repository's choosing.
  `.claude/skills`, `.claude/agents` and `.claude/rules` link into it. Run
  `git submodule update --init` after a clone or a pull that moves the pin.
- **The `docs/1.x`, `docs/templates/` and `scripts/` paths and the root README
  in the imported rules are read in `programme/`.** The pinned `programme/` is
  read-only: never change it from here.
- **Records are in the live checkout.**
  - `records/` and `applications/` paths are read and changed in the programme
    repository's live checkout, never in the pinned submodule.
  - The checkout is beside this repository's main worktree at `../programme`
    or wherever `PROGRAMME_DIR` says. Changes go on its `main`; a cloud session
    makes them by a short-lived pull request.
  - Dark Portal's records are under `applications/dark-portal/`.

## The session on the web

- The application's own notes issue is #49 *Notes for the local session*.

## Changes

- Every subject starts with this application's stamp, `dp X.Y.Z:`, the app
  version in `Cargo.toml`, and a space.
