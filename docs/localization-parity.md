# Localization parity

> **Last reviewed:** 2026-11-29 · **Last updated:** 2026-11-29 · **Change:** minor (Japanese: translate from English meaning and observable behaviour without copying proprietary wording; native review and current catalog counts; previously: Traditional Chinese (`zh-hant`) effect names are complete: 308 names and 21 categories (#2037)). Previously: minor (Polish (`pl`): menus 630, panels 695; recounted at this tree after #1774: Japanese 1,923 of ≈ 4,200 interface strings (46%, with 297 effect names), Simplified Chinese 1,935 (46%, with 307 effect names), Traditional Chinese 1,581 (38%, its panel catalog 951 rows after #2244); overall ≈ 24%; previously: minor, the panel/dialog catalogs grow by 303 rows in Japanese, Simplified Chinese and Traditional Chinese: panel tabs, form and dialog labels, context menus, tracker/graph/text-panel labels, credits and File-panel footers; previously: minor, catalogs recounted at `upstream/main` 470ea7a3: menus in 10 languages, panels in 6, Hangul probe (#599)) · **Target:** Adobe After Effects 2026

How much of EffectCraft's interface is translated, language by language, compared with After
Effects. [gaps.md](gaps.md) gap 16 and workstream G9 hold the work;
[target-app-parity.md](target-app-parity.md) the overall numbers.

## What After Effects ships

The installed After Effects 2026 (26.5.0.89) bundle has 11 `.lproj` localisations: English,
French, German, Italian, Japanese, Korean, Portuguese (Brazil), Russian, Spanish, Simplified
Chinese (`zh_CN`) and Traditional Chinese (`zh_TW`). Each translates the whole interface,
including effect names and parameters. It ships no Hindi, Arabic, Indonesian or Vietnamese
interface; Arabic and Hebrew text *in layers* is supported through its Middle Eastern text engine.

## How EffectCraft translates

- **Menus:** `crates/ui-egui/src/i18n.rs`, one catalog per language keyed by
  `(command, English label)`. A test (`menu_catalogs_have_no_stale_or_duplicate_rows`) fails on a
  row whose entry left the menu tree, on a repeated row or on an empty translation. Most catalogs
  have 636 rows at this tree (Polish 634, Georgian 635); the missing-translation report below lists
  entries without a row. The generated Effect menu is not part of
  that fixed tree: its entries and category submenus take their labels from the effect catalog
  below.
- **Panels, dialogs, buttons, tooltips:** `crates/ui-egui/src/i18n/ui.rs`, keyed by the English
  source string, with English fallback. Catalogs exist for Japanese (1,102 rows), Simplified
  Chinese (1,084), Traditional Chinese (1,039), Ukrainian (538), Brazilian Portuguese (720),
  Czech (532), Spanish (527), French (1,209), Polish (716) and Swedish (1,207); counted at this
  tree. Georgian has 714 base rows plus 190 Georgian-only panel rows (904 in all).
- **Effect names:** `crates/ui-egui/src/i18n/effects.rs`, keyed by **effect id**, in Simplified
  Chinese, Traditional Chinese, Japanese, French, Georgian and Swedish (308 rows each, plus each
  language's 21 categories). The registry's
  English name stays the effect's identity: `effect.list`, `effect.apply {"effect": …}`, scripts
  and expressions match on it, and the property tree stores it as the effect group's name. Only
  the drawing — the Effect menu, Effect Controls, the Timeline and Effects & Presets — goes
  through the catalog, so stored effect identities are the same whichever interface language opens
  the project, while their displayed names are localized. User-created layer names are stored
  verbatim and do not change when the interface language changes.
  A repeat (`Gaussian Blur 2`) keeps the index the engine appends, and a group the user renamed
  in Effect Controls stays verbatim. Adding a language there is two tables and one arm, and no
  panel changes: Traditional Chinese and Japanese now cover all 308 ids and 21 categories. Each
  language decides for itself which names stay English: Japanese keeps brand and technical names
  such as `Unmult`, while `VR` and `OCIO` carry Japanese tails, so a row repeating the English name
  can be a deliberate choice rather than a missing row.
- **Missing strings:** a string with no row in the interface language shows in English, and no
  test, build or release fails on a missing translation. The `missing_translations_report` test
  (`crates/ui-egui/src/i18n.rs`) prints, per language, the fixed menu entries, panel strings, effect
  names and effect categories that have no row. It always passes; `cargo xtask ci` runs it with
  `--nocapture`, so the list is in the gate log. Locally:
  `cargo test -p effectcraft-ui-egui --lib missing_translations_report -- --nocapture`.
- **Not translated anywhere yet:** effect *parameter* names (≈ 1,650, `crates/effects`),
  engine-generated text (property names, errors, undo labels), the Home screen's unwrapped
  literals (#574), Learn tutorials and documentation.
- **Language choice:** Settings ▸ General ▸ Language, or Match System
  (`match_system_uses_the_system_language_where_there_is_a_catalog`).
- **Fonts:** no bundled CJK font; the UI installs system fallbacks probed by script (Kana, Han,
  Arabic, Hebrew, Devanagari, Bengali, Gurmukhi, Gujarati, Tamil, Telugu, Kannada, Malayalam,
  Thai and Hangul: `crates/ui-egui/src/theme.rs`; the Hangul probe was added for #599, closed). The web build has no system fonts.
- **Script support in the interface:** egui draws text without complex shaping or right-to-left
  layout, so an Arabic or Hindi interface would render unshaped and left to right. **In text
  layers** (`crates/text`) shaping (harfrust), bidi (UAX #9), vertical text and Tate-Chu-Yoko
  work; text-layer typing goes through the IME (`viewer_text.rs` handles preedit and commit).

## Choosing a Japanese word

New localization work belongs in `storytold/craft-i18n`, as required by AGENTS.md. This section
documents maintenance of the legacy catalogs embedded in this repository. It is about Japanese,
and only Japanese. What a Simplified Chinese, Traditional
Chinese or any other catalog says is for the people who read that language to decide; a change to
one of those catalogs belongs with them, and this document records the reasoning for Japanese
rather than setting a standard another language should follow. A contributor who does not read a
language has no standing to choose its words, which is the same courtesy this catalog asks for
itself.

One rule, and the consequences that follow from it: **translate the English source meaning into
natural Japanese, using observable behaviour only as evidence.** Do not copy wording from a
proprietary interface or its documentation. An agent that writes code must not operate a
proprietary application to gather strings; a person may record a behaviour specification without
copying the product's wording, and a native Japanese reviewer confirms the final term.

| Situation | What the catalog does | Why |
|---|---|---|
| The English names a command, panel or control | Translate its meaning into natural Japanese | The label must explain what the command does, not imitate another product's wording |
| The English is a brand, format or technical identifier | Keep it unchanged unless a documented public term exists | Renaming an identifier makes scripts, project files and documentation disagree |
| EffectCraft has no such feature | Add no row for a control the application does not draw | Translating an absent control creates noise and a false parity claim |
| The string belongs only to EffectCraft | Translate it from the English source and say so in a comment | There is no external wording to copy; leaving it English makes the dialog half-translated |
| The English is ambiguous or the Japanese has several natural choices | Ask a native reviewer; keep English until the choice is reviewed | A fluent-looking synonym can still be wrong for the intended audience |

### Adding or changing a row

1. Start from the English source and the command's observable behaviour. Write a short behaviour
   specification if the intended result needs explanation; do not copy proprietary strings.
2. Add the row to the table that draws the string: `i18n.rs` for fixed menus, `i18n/ui.rs` for
   panels, dialogs, tooltips and property groups, or `i18n/effects.rs` for effect names. A panel
   literal must first be routed through `tr` / `tr_args` / `label`.
3. Pin the behaviour in the test that belongs to it, using the catalog's actual key: command plus
   English label for menus, English source for panels/dialogs, and effect id plus registry name for
   effects. A row moved to another command or source must fail the test.
4. Have a native Japanese reviewer confirm the term. The pull request states the English source,
   the behaviour evidence and who reviewed the Japanese. Proprietary screenshots and copied UI
   text do not belong in the repository or the review evidence.

### Where Japanese stands at this tree

Counted on 2026-11-29 from the `const` tables (rows, not distinct English sources):

| Catalog | Japanese rows | Comparison | Left |
|---|---|---|---|
| Fixed menus (`i18n.rs`) | 636 | Simplified Chinese 636 | — |
| Panels, dialogs, tooltips, property groups (`i18n/ui.rs`) | 1,102 | Simplified Chinese 1,084 | unwrapped literals: Home screen, engine-built tooltips, errors, undo labels |
| Effect names (`i18n/effects.rs`) | 308 of 308 | Simplified Chinese 308 | parameter names are not routed through a catalog |
| Effect parameter names | 0 of ≈ 1,650 | all | not routed through a catalog yet |

Native-speaker review is not complete. Some rows retain brand or technical names, and some were
translated from the English source; their provenance should be audited rather than described as
if every row came from one method.

## Measurement

Historical snapshot: measured 10 October 2026 at `origin/main` 1446e27, recounted on 22 October 2026
at `ad8b6acb`, and recounted again after #1774 by counting catalog rows (`const` tables in
`crates/ui-egui/src/i18n.rs`, `i18n/ui.rs` and `i18n/effects.rs`: 630 menu rows, 998
panel/dialog sources in Simplified Chinese, 951 in Traditional Chinese and 996 in Japanese). The
denominator, **≈ 4,200 user-visible strings**, is a rounded estimate: the 630 fixed menu entries,
the 998 panel/dialog sources, 308 effect names, ≈ 1,650 distinct effect parameter names and
≈ 620 other unwrapped interface strings (Home screen literals, engine-built tooltips, error and
status messages). It counts distinct strings, not catalog rows; engine messages are only partly
counted, so the true percentages are slightly lower.

| Language | Code | UI strings translated | Dialogs / tooltips / help | Script support | Native review | Status | To `full` |
|---|---|---|---|---|---|---|---|
| English | `en` | ≈ 4,200 (100%, source) | All; docs in English | — | yes | full | — |
| Simplified Chinese | `zh-hans` | 2,028 (≈ 48%): menus 636 rows, panels 1,084, effect names 308 | Panels and dialogs partly; no help, effect names translated and their parameter names not; Home screen literals unwrapped (#574, closed) | System CJK fallback; Han follows the UI language; CJK text in comps renders wrongly (#453); IME in text layers | no | partial | 6–9 h + review |
| Spanish | `es` | 1,163 (≈ 28%): menus 636 rows, panels 527 | Menus only; the panel catalog from #996 | Latin, fine | no | partial | 9–12 h + review |
| Hindi | `hi` | 0 | — | UI: Devanagari fallback font but no shaping; text layers shape Devanagari | no | none (After Effects: none) | 9–13 h + shaping in the UI |
| Arabic | `ar` | 0 | — | UI: Arabic fallback font but no shaping and no RTL layout; text layers: bidi + shaping | no | none (After Effects: none) | 9–13 h + 15–25 h RTL UI |
| French | `fr` | 2,153 (≈ 51%): menus 636 rows, panels 1,209, effect names 308 | Panels and dialogs at the source list of the other panel catalogs; effect names and their 21 categories; no help; machine-translated from the English, not yet native-speaker proofread | Latin, fine | no | partial | 2–4 h + review |
| Portuguese (Brazil) | `pt-br` | 1,356 (≈ 32%): menus 636 rows, panels 720 | Panels and dialogs at the Chinese catalogs' source list; the six keys main added after that count are translated too; AI-assisted, not yet native-speaker proofread | Latin, fine | no | partial | independent native review |
| Indonesian | `id` | 0 | — | Latin, fine | no | none (After Effects: none) | 8–12 h + review |
| Japanese | `ja` | 2,046 (≈ 49%): menus 636 rows, panels 1,102, effect names 308 | Panels and dialogs partly; no help, effect names complete and their parameter names not; Home screen literals unwrapped (#574, closed) | Japanese system fallback; vertical text and Tate-Chu-Yoko in text layers; IME | no | partial | 6–9 h + review |
| German | `de` | 636 (≈ 15%) | Menus only (open PR #666 adds interface translations) | Latin, fine | no | menus only | 7–10 h + review |
| Korean | `ko` | 0 | — | Hangul fallback probe added (#599, closed); not checked on macOS here | no | none | 9–13 h + review |
| Vietnamese | `vi` | 0 | — | Latin with stacked diacritics; untested | no | none (After Effects: none) | 8–12 h + review |

Other languages EffectCraft ships (6):

| Language | Code | UI strings translated | Status | To `full` |
|---|---|---|---|---|
| Traditional Chinese | `zh-hant` | 1,983 (≈ 47%): menus 636 rows, panels 1,039, effect names 308 (+ 21 categories, not counted, as for the other languages) | partial; effect names complete, parameter names and engine text still in English | 3–5 h + review |
| Ukrainian | `uk` | 1,174 (≈ 28%): menus 636 rows, panels 538 | partial | 6–9 h + review |
| Polish | `pl` | 1,350 (≈ 32%): menus 634 rows, panels 716 | partial; unwrapped UI, effects and engine text still in English; AI-drafted, native review welcome | Remaining strings + native review |
| Czech | `cs` | 1,168 (≈ 28%): menus 636 rows, panels 532 | Existing catalog entries covered; unwrapped UI, effects and engine text still in English; AI-assisted, not yet native-speaker proofread | Remaining strings + independent native review |
| Georgian | `ka` | 1,847 (≈ 44%): menus 635 rows, panels 904 (714 base plus 190 Georgian-only rows), effect names 308 + 21 categories; native-speaker reviewed | partial | 5–8 h |
| Swedish | `sv` | 2,151 (≈ 51%): menus 636 rows, panels 1,207, effect names 308 and categories 21 | Settings, Edit menu and Match System (`sv-*` locales) offer it; parameter and engine text still in English; not yet native-speaker reviewed | Remaining strings + native review |

Russian (`ru`) has a menu catalog (636 rows, ≈ 15%); After Effects also ships Italian, which EffectCraft does not (8–12 h).

**Overall: ≈ 29%**, the average coverage of After Effects' 10 non-English languages
(Simplified Chinese 48%, Traditional Chinese 47%, Japanese 49%, Brazilian Portuguese 32%,
Spanish 28%, French 51%, German and Russian 15%, Korean and Italian 0%; 285 / 10, was ≈ 24% before #2037's effect names and ≈ 21% on
22 October; Ukrainian (≈ 28%) and Czech (≈ 28%) are EffectCraft-only and stay out of that
average). This is the localization row in [target-app-parity.md](target-app-parity.md#by-dimension).

**Effort.** One-time work first: route parameter names and engine messages through
a catalog, wrap the remaining panel literals, and add a Hangul probe (10–20 h). Then each language
needs ≈ 2,600 more strings (≈ 5–9 h per language at the pace of #398 and #401). Parity with After
Effects' 10 non-English languages: **≈ 60–110 h**; the four extra languages
(Hindi, Arabic, Indonesian, Vietnamese) add ≈ 50–80 h, most of it right-to-left layout and
complex shaping in the interface. Every language needs native-speaker review, which only a human
can give; only Georgian, contributed by a native speaker (#1843), has had it.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-11-29 | minor | Japanese wording guidance now follows the clean-room rule: translate from English meaning and observable behaviour, do not copy proprietary wording, require native review, and record current counts (menus 636, panels 1,102, effects 308) |
| 2026-11-03 | minor | Traditional Chinese (`zh-hant`): effect names complete — 308 names and 21 categories (#2037); the menu and panel catalogs stay at 630 and 951 rows |
| 2026-10-30 | minor | Recounted on the merged tree after #1774: Japanese 1,923 (46%, 297 effect names), Simplified Chinese 1,935 (46%, 307 effect names), Traditional Chinese 1,581 (38%, 951 panel rows after #2244's prune); overall ≈ 24% |
| 2026-10-22 | minor | Panel/dialog second step: 300 more catalog rows in Japanese, Simplified Chinese and Traditional Chinese, plus the three rows the review found missing (Basic, Advanced and Play/Stop) — panel tabs, form and dialog labels, panel context menus, the tracker and graph controls, text-panel options, File-panel footers and credits; the panel tables are now 996 Japanese and 998 Simplified Chinese rows, all drawn through `tr`/`tr_args`, with the tests keeping the three catalogs listing the same sources; the 30 October recount above carries the share |
| 2026-10-18 | minor | Brazilian Portuguese completes its panel catalog (278 new rows, 417 → 695, the Chinese catalogs' source list); the doc recount closes the drift the batch merges left in every language's panel count; AI-assisted, not yet native-speaker proofread |
| 2026-10-14 | minor | Georgian (`ka`): menus 628, panels 886 (191 Georgian-only, in `GEORGIAN_PANELS`), effect names and categories in `effects.rs` |
| 2026-10-29 | minor | Polish (`pl`): menus 630, panels 695 |
| 2026-10-13 | minor | Effect names and the generated Effect menu leave English: `i18n/effects.rs` adds 306 rows keyed by effect id (Simplified Chinese, from After Effects 2026's interface and Adobe's Chinese documentation for the `CC` series) and the 21 category names. Parameter names are still English; no other language has rows |
| 2026-10-12 | minor | Recounted: Russian, French, German and Czech menus (#873, #987), Brazilian Portuguese and Czech panels (#830, #987), Hangul probe (#599); overall ≈ 12% to ≈ 18%; Korean and Italian still absent |
| 2026-10-11 | minor | Ukrainian panel catalog brought level with the Chinese ones (495 of 496 rows, counted at this commit); its share rises to ≈ 29%. The other languages' panel counts are the 10 October measurement |
| 2026-10-10 | major | First localization parity document: catalog rows counted for all six languages, the twelve-language table, After Effects' 11 shipped languages from its bundle |
