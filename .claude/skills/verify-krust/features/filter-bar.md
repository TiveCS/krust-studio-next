# Filter bar

The conditions of a table are chips on one line under its toolbar, with `AND` or `OR` between them. An outline shows what `AND` binds, so the grouping on screen is the one that runs. Every change shows its rows at once.

## Sub-features

- `filter-add` adds a condition: column, operator, value, Enter.
- `filter-switch` switches one `AND` or `OR` with a click.
- `filter-edit` changes a condition in a small popover under its chip.
- `filter-group` puts a chip and the next one in a group, and takes the group apart again.
- `filter-remove` removes one condition, or all with Clear.

## How to get to it (user POV)

- Click Filter in the toolbar of a table, or Add at the end of the chips.
- Click a chip to edit it, or reach it with Tab and press Enter.
- Right-click a chip, or press Shift+F10 on it, for Edit condition, Duplicate, Group with next, Ungroup and Remove.

## Driving it with krustctl

Preconditions: the baseline.

- **Make the table.** Twelve orders, one day apart from November 28. `krustctl pg "drop table if exists verify_filters; create table verify_filters(id int primary key, customer text, email text, status text, total numeric(12,2), created_at timestamptz, notes text); insert into verify_filters select g, 'Customer '||g, 'c'||g||case when g%4=1 then '@kantor.co.id' else '@mail.test' end, (array['paid','pending','refunded'])[1+g%3], g*10000, timestamptz '2026-11-27 09:00+00' + g * interval '1 day', case when g%2=0 then 'Gift wrap' end from generate_series(1,12) g"`
- **Add a condition.** The column has the keyboard: Enter opens its list, typing searches it. After a pick the value has the keyboard. `krustctl click verify-postgres --role "page tab"` `krustctl click verify_filters --role "tree item"` `krustctl wait "12 rows"` `krustctl click Filter --role "push button"` `krustctl wait Condition --role dialog` `krustctl key Return` `krustctl type created` `krustctl wait notes --role "list item" --gone` `krustctl key Return` `krustctl click Operator --role "combo box"` `krustctl click "≥" --role "list item"` `krustctl type 2026-12-01` `krustctl key Return` `krustctl wait "created_at ≥ 2026-12-01"` `krustctl wait "9 rows"`
- **Add one without a value.** Picking the operator applies it. `krustctl click Add` `krustctl key Return` `krustctl type notes` `krustctl wait email --role "list item" --gone` `krustctl key Return` `krustctl click Operator --role "combo box"` `krustctl click "IS NOT NULL" --role "list item"` `krustctl wait "notes IS NOT NULL"` `krustctl wait "5 rows"`
- **Add a third.** A text column starts on "contains". `krustctl click Add` `krustctl key Return` `krustctl type email` `krustctl wait notes --role "list item" --gone` `krustctl key Return` `krustctl type "@kantor.co.id"` `krustctl key Return` `krustctl wait "email contains @kantor.co.id"` `krustctl wait "0 rows"` `krustctl wait "Filter 3"`
- **Switch AND to OR.** An outline appears around the two that `AND` still joins. `krustctl click AND --nth 1` `krustctl wait OR` `krustctl wait Group` `krustctl wait "8 rows"` `krustctl shot filter-bar-mixed` `krustctl pg "select count(*) from verify_filters where created_at >= '2026-12-01' and notes is not null or email like '%@kantor.co.id%'" --is 8`
- **Group with next.** The outline moves, and other rows pass. `krustctl click "notes IS NOT NULL" --right` `krustctl wait "Group with next"` `krustctl shot filter-bar-menu` `krustctl click "Group with next"` `krustctl wait "7 rows"` `krustctl shot filter-bar-grouped` `krustctl pg "select count(*) from verify_filters where created_at >= '2026-12-01' and (notes is not null or email like '%@kantor.co.id%')" --is 7`
- **Ungroup.** `krustctl click "email contains @kantor.co.id" --right` `krustctl click Ungroup` `krustctl wait "8 rows"`
- **Edit a condition.** Escape changes nothing, Enter applies. `krustctl click "created_at ≥ 2026-12-01"` `krustctl wait Condition --role dialog` `krustctl type 2026-12-05` `krustctl shot filter-bar-edit` `krustctl key Escape` `krustctl wait Condition --role dialog --gone` `krustctl wait "8 rows"` `krustctl click "created_at ≥ 2026-12-01"` `krustctl type 2026-12-05` `krustctl key Return` `krustctl wait "created_at ≥ 2026-12-05"` `krustctl wait "6 rows"`
- **A bad value says why.** The banner shows the server's error until the condition changes. `krustctl click "created_at ≥ 2026-12-05"` `krustctl type tomorrowish` `krustctl key Return` `krustctl wait "invalid input syntax" --part` `krustctl click "Remove created_at ≥ tomorrowish"` `krustctl wait "9 rows"`
- **Without the mouse.** The rows have the keyboard after an edit. Shift+Tab walks back through Clear, Add and the chips to the `OR`; Space switches it, and Shift+F10 opens a chip's menu. `krustctl key shift+Tab` `krustctl key shift+Tab` `krustctl key shift+Tab` `krustctl key shift+Tab` `krustctl key shift+Tab` `krustctl key space` `krustctl wait "0 rows"` `krustctl wait AND` `krustctl key shift+Tab` `krustctl key shift+Tab` `krustctl key shift+F10` `krustctl wait "Group with next"` `krustctl key Escape` `krustctl wait "Group with next" --gone`
- **Clear.** `krustctl click Clear` `krustctl wait "12 rows"` `krustctl wait Add --gone`
- **Clean up.** `krustctl pg "drop table verify_filters"`

## Gotchas

- The column search lists every name that contains the text, in table order, so `id` also finds `customer_id`. Type enough of the name.
- `AND` and `OR` appear once per pair. `--nth` counts them from the left.
- "Group with next" is missing on the last chip and inside a group. "Ungroup" shows only inside a group.
- A copy from Duplicate is joined by `AND`, so the rows stay the same until it changes.
