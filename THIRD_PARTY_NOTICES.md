# Third-party notices

SchemaHouse is licensed under the MIT License (see `LICENSE`). It bundles the third-party fonts below,
each under its own licence. Rust crate dependencies are checked with
`cargo deny --workspace check licenses bans` (see `deny.toml` and
`docs/clean-room.md`); `--workspace` covers every workspace member, including
`sh-cli` (the `schemahouse-cli` binary), not only the app.

## IBM Plex Sans, IBM Plex Mono and IBM Plex Math

- **Files:** `assets/fonts/IBMPlexSans-Regular.ttf`,
  `assets/fonts/IBMPlexSans-Medium.ttf`,
  `assets/fonts/IBMPlexSans-SemiBold.ttf`,
  `assets/fonts/IBMPlexMono-Regular.ttf`,
  `assets/fonts/IBMPlexMath-Regular.ttf` (the symbol fallback). All are
  embedded into the app binary with `include_bytes!` by `src/app/fonts.rs`,
  unmodified.
- **Copyright:** Copyright © 2017 IBM Corp. with Reserved Font Name "Plex".
- **Licence:** SIL Open Font License, Version 1.1 (`OFL-1.1`). Full text in
  [`assets/fonts/OFL.txt`](assets/fonts/OFL.txt), copied from the release's
  `LICENSE.txt`; it must ship alongside the app.
- **Source:** the official IBM Plex repository, <https://github.com/IBM/plex>.
  - IBM Plex Sans: release tag `@ibm/plex-sans@1.3.6` (font version 3.6),
    asset
    <https://github.com/IBM/plex/releases/download/%40ibm/plex-sans%401.3.6/ibm-plex-sans.zip>,
    files `ibm-plex-sans/fonts/complete/ttf/IBMPlexSans-{Regular,Medium,SemiBold}.ttf`.
  - IBM Plex Mono: release tag `@ibm/plex-mono@2.5.0` (font version 2.5),
    asset
    <https://github.com/IBM/plex/releases/download/%40ibm/plex-mono%402.5.0/ibm-plex-mono.zip>,
    file `ibm-plex-mono/fonts/complete/ttf/IBMPlexMono-Regular.ttf`.
  - IBM Plex Math: release tag `@ibm/plex-math@1.1.0`, asset
    <https://github.com/IBM/plex/releases/download/%40ibm/plex-math%401.1.0/ibm-plex-math.zip>,
    file `ibm-plex-math/fonts/complete/ttf/IBMPlexMath-Regular.ttf`.
  - All three releases ship the identical OFL `LICENSE.txt`.
- **SHA-256:**

  | File | SHA-256 |
  |---|---|
  | `IBMPlexSans-Regular.ttf` | `b47ebd72b5ce53b60f909033ff84d6fc12358cc147e2981f8c321ad3f36246b6` |
  | `IBMPlexSans-Medium.ttf` | `a494d5a69fa094f7071a9ffbc98e86c85337d1a29f3fc1ff7c2e1c46161ddf27` |
  | `IBMPlexSans-SemiBold.ttf` | `c51119b25f4a296da2b66edf3201b9aa1735091ed7efc1fca0313346f3851a4d` |
  | `IBMPlexMono-Regular.ttf` | `7c6fbddca4b700be918f5f6183d9bd4464fa427fe435f0b480d77fe2bb8c5a43` |
  | `IBMPlexMath-Regular.ttf` | `10d07a23cb322725f83ca51748a4c7a61cf14caf2c4d880d793c65d3a1402533` |
  | `OFL.txt` | `7e6b2818edbd8f6a01ae80641cc8f16a51080d08fb4e532be3a0b6f74adb07da` |

## egui default fonts (`epaint_default_fonts` crate)

egui's bundled fonts come in through the `epaint_default_fonts` crate
(licence `(MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0`) and stay in
the app as fallbacks and as the diagram face:

- **Ubuntu Light** (Ubuntu Font Licence 1.0): canvas table text and the
  SVG/PNG export (`sh-export` measures, renders and, on request, embeds
  the same bytes).
- **Hack Regular** (MIT, Copyright 2018 Source Foundry Authors; DejaVu
  portions public domain; Bitstream Vera portions Copyright 2003 Bitstream,
  Inc., under the Bitstream Vera License): column types on canvas table
  cards (the `diagram-mono` family) and in the SVG/PNG export, where
  `sh-export` measures, renders and, with "embed font", embeds the same
  bytes in exported SVG files; also a monospace and symbol fallback. The
  font is used unmodified under its original name, as the Bitstream Vera
  License requires. Its MIT and Bitstream Vera notices
  (`fonts/Hack-Regular.txt` in the crate) must ship with the app.
- **egui-icons** (subset of emoji-icon-font, MIT): the
  `egui::special_emojis` glyphs.

Their licence texts ship inside that crate (`fonts/UFL.txt`,
`fonts/OFL.txt`, `fonts/Hack-Regular.txt`,
`fonts/emoji-icon-font-mit-license.txt`).

## schemahouse-cli and the HTML viewer

- **Rust crates new with the CLI:** `clap`, `clap_builder`, `clap_derive`,
  `clap_lex` and `anstyle`, each `MIT OR Apache-2.0`, used only by `sh-cli`.
  They are covered by the `cargo deny --workspace` check above.
- **Fonts:** `schemahouse-cli` links `sh-export`, so it carries the same
  Ubuntu Light and Hack Regular bytes from `epaint_default_fonts` as the app
  (see above), unmodified. It needs no IBM Plex font and does not include
  them.
- **Viewer files:** every HTML viewer that the CLI or the app's Export dialog
  writes embeds Ubuntu Light and Hack Regular as base64 `@font-face` data, and
  carries both licence texts in its footer ("Licences"), so the licences travel
  with each exported file. The texts come from
  [`crates/sh-export/src/viewer/assets/UFL.txt`](crates/sh-export/src/viewer/assets/UFL.txt)
  (Ubuntu Font Licence 1.0) and
  [`crates/sh-export/src/viewer/assets/Hack-LICENSE.txt`](crates/sh-export/src/viewer/assets/Hack-LICENSE.txt)
  (Hack's MIT licence with the Bitstream Vera License).
- **CLI archives:** each release archive ships this file and both licence texts
  under `licenses/` next to the binary.
