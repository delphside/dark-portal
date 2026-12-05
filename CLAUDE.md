# Dark Portal: the rules that are its own

@programme/CLAUDE.md

## Where the programme lives

- The generic rules, skills and agents are in the `programme/` submodule
  (`delphside/programme`), pinned at a commit of this repository's choosing.
  `.claude/skills` and `.claude/agents` link into it. Run
  `git submodule update --init` after a clone or a pull that moves the pin.
- **The `docs/1.x` paths in the imported rules are read in `programme/`.**
- **Records are in the live checkout.**
  - `records/` and `applications/` paths are read and changed in the programme
    repository's live checkout, never in the pinned submodule.
  - The checkout is beside this repository's main worktree at `../programme`
    or wherever `PROGRAMME_DIR` says. Changes go on its `main`; a cloud session
    makes them by a short-lived pull request.
  - Dark Portal's records are under `applications/dark-portal/`.

## The session on the web

- The application's own notes issue, where a web session leaves its note for
  the local session when no issue concerns the work, is #11.

## Changes

- Every subject starts with this application's stamp, `dp X.Y.Z:`, the app
  version in `Cargo.toml`, and a space.
