# Configurator icon atlas (`designer_icons.atlas`)

Runtime asset for `src/ui/designer_skin.rs` (the Configurator / designer skin).

## Why a raw RGBA atlas

`eframe` is built without an image-decoding feature (no `image`/`png` crate in
`Cargo.toml`), so embedded PNGs cannot be decoded without adding a dependency.
Instead the icons are packed into one small binary atlas that is embedded with
`include_bytes!` and uploaded once to egui as a nearest-filtered texture:

```
"DSGN" | u16 atlas_width | u16 atlas_height | 4 pad bytes | RGBA8 pixels (row-major)
```

Current atlas: 256x68, one 8x8 opaque white block (`px_white`) used by
`designer_skin::fill` for crisp flat fills.

## Where the pixels come from (real 1C 8.3)

* Toolbar icons (both rows), tree-panel buttons (`+`, pencil, copy, X, up/down,
  list, search clear), scrollbar arrows are **not** in the atlas as separate
  images - only the panel buttons and expanders are. All icon sprites are
  cropped pixel-for-pixel from the real Configurator screenshot
  `rea-1c/evidence/vm_agent_a_cfg1.png` (1024x768, 1C 8.3.27.1508 on the
  measurement VM):
  - toolbar row 1/2: new, open, save, cut, copy, paste, print, print preview,
    undo, redo, find, find next, find prev/next, windows, person, question,
    doc list, info, diagram, doc-X, database, table, run;
  - tree panel header: close X, dock pin; actions band: dropdown, plus,
    pencil, copy-plus, delete, up, down, list; search clear X;
  - tree expanders: plus / minus circles (9x9);
  - tree icons: configuration, common, constants, справочники, документы,
    перечисления, отчёты, обработки, журналы документов, планы видов
    характеристик/счетов/видов расчёта, регистры сведений/накопления,
    нумераторы, последовательности, реквизиты (bar), табличные части, формы,
    команды, макеты.
  The sprites are stored opaque because they sit on the exact 1C cream
  (`#F5F2DD`) or white backgrounds they are drawn back onto.
* The 16x16 application icon (`app_icon`) is the real 16x16 entry of the
  installed `configt.dll` `RT_GROUP_ICON 101` (extracted to
  `rea-1c/evidence/res/icons/configt_dll_g101.ico`, 16x16 variant kept as
  `tools/configt_g101_16.png` with its alpha channel).

## Regenerating

```
C:\tmp\rea-tools\python\python.exe assets\tools\gen_designer_atlas.py
```

`tools/gen_designer_atlas.py` reads `vm_agent_a_cfg1.png` from
`rea-1c/evidence/` and `tools/configt_g101_16.png`, recomputes each sprite's
ink bounding box, repacks the atlas and prints the `(src_x, src_y, w, h,
atlas_x, atlas_y)` table that is mirrored in `SPRITES` in
`src/ui/designer_skin.rs`. If sprites are added, re-run the generator and
update both the `Spr` enum and the `SPRITES` table.
