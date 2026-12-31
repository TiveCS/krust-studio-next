# Approved screens

PNG exports of the approved frames in `design.figcraft` that are not built yet, for agents that cannot open the Troupe canvas. The written decisions are in the matching section of `docs/plan.md`. Where a picture and the text differ, the text wins.

| Section in `docs/plan.md` | Screens |
|---|---|
| `F14` Structure tab, with the pickers of `F13` (built) | `structure-1-foreign-key-search.png`, `structure-2-foreign-key-set.png`, `structure-3-pickers.png` |
| `F11` foreign key peek and picker (built) | `foreign-key-1-peek.png`, `foreign-key-2-picker.png` |
| `F12` filter bar, option `A` (built) | `filter-bar-1-mixed.png`, `filter-bar-2-edit-condition.png`, `filter-bar-3-group-with-next.png`, `filter-bar-4-grouped-result.png` |
| `F17` grid selection, undo and redo | `grid-actions-1-rows-picked.png`, `grid-actions-2-undo.png` |
| `F7` grid select, copy, paste | `grid-copy-1-block-menu.png`, `grid-copy-2-rows.png`, `grid-copy-3-pasted-past-end.png` |
| `F3` value editor (built) | `value-editor-1-json.png`, `value-editor-2-json-broken.png`, `value-editor-3-read-only.png` |

- The canvas draws all text in Inter. The app uses Geist for the UI, and JetBrains Mono for code, IDs, numbers and dates.
- Colors come from the Krust tokens in the app's theme, not from sampling the pictures.
- The `grid-copy` and `foreign-key` screens show filter chips in the toolbar. The `F12` screens replace that placement with a row under the toolbar.
- When a frame changes on the canvas, export it again under the same name.
