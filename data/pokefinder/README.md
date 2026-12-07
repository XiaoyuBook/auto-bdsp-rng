# PokéFinder BDSP data

`pokefinder-bdsp.json` contains the `revision`, `targets`, `natures` and `characteristics` fields, in their original order, from the generated `src/generated/bdsp-data.json` in `auto-poke-rng` revision `da08804018bc4343635bb04756c282c92650f880`. The full source JSON has SHA-256 `eebe186cee77ada28c540d666acf3232641278c02244d303b0db9386684804e8`. The subset has SHA-256 `652fed5a9aabfdc5ff66e5d1f1377b6f97da15ca0df03bca4257e00ecf9c9cf9` with LF line endings.

The original files are `Core/Resources/EncounterTables/Gen8/encounters.json`, `Core/Resources/i18n/zh/natures_zh.txt`, and `Core/Resources/i18n/zh/characteristic_zh.txt` at [PokéFinder 4.3.2, revision 2d5c6afed9240f2bdb98634b5b8b1fab352aefa5](https://github.com/Admiral-Fish/PokeFinder/tree/2d5c6afed9240f2bdb98634b5b8b1fab352aefa5). Copyright © 2017–2024 Admiral_Fish, bumba, and EzPzStreamz. The data is provided under GPL-3.0-or-later. See [LICENSE.PokeFinder.txt](LICENSE.PokeFinder.txt).

The Rust generator uses the tables derived from these sources in `crates/bdsp_rng/src/species_data.rs`. The browser sample reads `iv-species-bdsp.json` for the species catalogue.
