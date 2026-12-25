# Foreign keys

A foreign key cell shows the row it points at in a small view of the other table, and editing the cell picks another row by searching. A pick waits for Review & apply like any other edit.

## Sub-features

- `fk-peek` shows the referenced row, the rows after it, and a search.
- `fk-columns` picks which columns the view shows.
- `fk-pick` searches and picks a row, by keyboard and by mouse.
- `fk-typed` keeps a typed key as typed.
- `fk-composite` fills every column of the key from one row.

## How to get to it (user POV)

- Point at a foreign key cell that is not `NULL`, or select it, and click the magnifier. Or select it and press Alt+Enter.
- Edit the cell: double-click it, or select it and press Enter or F2.
- In a table without a primary key every one of these opens the peek.

## Driving it with krustctl

Preconditions: the baseline.

- **Make the tables.** 400 customers, orders that point at them, and a composite key. `krustctl pg "drop table if exists verify_orders, verify_customers, verify_sites, verify_regions; create table verify_customers(id bigint primary key, name text not null, email text, tier text, created_at date, phone text, street text, city text, country text, note text); insert into verify_customers select g, 'Customer '||g, 'c'||g||'@mail.test', (array['gold','standard','platinum'])[1+g%3], date '2025-03-14' + g%300, null, null, null, 'ID', null from generate_series(2001,2400) g; update verify_customers set name='Dewi Anggraini', email='dewi@mail.test' where id=2071; update verify_customers set name='Ratna Sari', email='ratna.sari@mail.test' where id=2073; update verify_customers set name='Ratih Permana', email='ratih@mail.test' where id=2127; update verify_customers set name='Brata Wijaya', email='brata@mail.test' where id=2210; create table verify_orders(id int primary key, customer_id bigint references verify_customers(id), email text, status text); insert into verify_orders values (1, 2071, 'dewi@mail.test', 'paid'), (2, 2150, 'b@mail.test', 'pending'), (3, 2300, 'c@mail.test', 'paid'), (4, null, 'd@mail.test', 'refunded')"` `krustctl pg "create table verify_regions(tenant int, code int, name text, primary key (tenant, code)); insert into verify_regions values (1, 5, 'North'), (1, 6, 'East'), (2, 7, 'West'); create table verify_sites(id int primary key, tenant_id int, region int, foreign key (tenant_id, region) references verify_regions(tenant, code)); insert into verify_sites values (1, 1, 6)"`
- **Peek.** Select the cell of order 1 and click its magnifier. The referenced row comes first. `krustctl click verify-postgres --role "page tab"` `krustctl click verify_orders --role "tree item"` `krustctl wait "4 rows"` `krustctl click 2071 --role "table cell"` `krustctl click "Peek at row"` `krustctl wait "id = 2071"` `krustctl wait "2071 · Dewi Anggraini" --part` `krustctl wait "2072 · Customer 2072" --part` `krustctl shot foreign-key-peek`
- **Search in the peek.** Type at once: the search box has the keyboard. `krustctl type rat` `krustctl wait "3 matches in id, name, email and 6 more"` `krustctl wait "2127 · Ratih Permana" --part` `krustctl key Escape` `krustctl wait "3 matches" --part --gone`
- **Pick the columns.** Alt+Enter opens the peek again. The column menu searches as you type. `krustctl key alt+Return` `krustctl wait "id = 2071"` `krustctl click "of 10 columns" --part` `krustctl type country` `krustctl wait phone --role "check box" --gone` `krustctl click country --role "check box"` `krustctl shot foreign-key-columns` `krustctl key Escape` `krustctl wait "· ID" --part` `krustctl key Escape` `krustctl wait "id = 2071" --gone`
- **Pick by searching.** F2, type, Enter. The first match is highlighted, and the current row stays in the list. `krustctl key F2` `krustctl wait "id = 2071"` `krustctl type rat` `krustctl wait "3 matches in id, name, email and 6 more"` `krustctl shot foreign-key-pick` `krustctl key Return` `krustctl wait "1 change"` `krustctl wait 2073 --role "table cell"`
- **Pick with the mouse.** `krustctl click 2150 --role "table cell" --double` `krustctl wait "id = 2150"` `krustctl type brata` `krustctl wait "1 match in id, name, email and 6 more"` `krustctl click "2210 · Brata Wijaya" --part` `krustctl wait "2 changes"`
- **Type a key.** Enter right after the last digit. The key is written as typed. `krustctl key Down` `krustctl key Return` `krustctl wait "id = 2300"` `krustctl type 2005` `krustctl key Return` `krustctl wait "3 changes"` `krustctl wait 2005 --role "table cell"`
- **Set NULL.** Undo the typed key first, then clear the cell. `krustctl key ctrl+z` `krustctl wait "2 changes"` `krustctl key Return` `krustctl wait "id = 2300"` `krustctl click "Set NULL"` `krustctl wait "3 changes"`
- **Apply.** `krustctl key ctrl+s` `krustctl click "Apply 3 changes"` `krustctl wait "3 changes" --gone` `krustctl pg "select string_agg(id || ':' || coalesce(customer_id::text, 'null'), ' ' order by id) from verify_orders" --is "1:2073 2:2210 3:null 4:null"`
- **Open the table.** `krustctl click 2073 --role "table cell"` `krustctl key alt+Return` `krustctl click "Open table"` `krustctl wait verify_customers --role "page tab"` `krustctl wait "400 rows"`
- **Pick a composite key.** One pick fills both cells, and one undo takes both back. `krustctl click verify_sites --role "tree item"` `krustctl wait "1 row"` `krustctl click 6 --role "table cell" --double` `krustctl wait "tenant = 1, code = 6"` `krustctl type west` `krustctl wait "1 match in tenant, code, name"` `krustctl key Return` `krustctl wait 7 --role "table cell"` `krustctl key ctrl+z` `krustctl wait 6 --role "table cell"` `krustctl wait "1 change" --gone` `krustctl key ctrl+y` `krustctl key ctrl+s` `krustctl click "Apply 1 change"` `krustctl wait "1 change" --gone` `krustctl pg "select tenant_id, region from verify_sites" --is "2|7"`
- **Clean up.** `krustctl pg "drop table verify_orders, verify_customers, verify_sites, verify_regions"`

## Gotchas

- A second click on a selected cell selects its row, and Alt+Enter then opens nothing. Move with the arrow keys instead.
- Words such as `rat` are no value for a number column. Enter without a match writes nothing and keeps the picker open, and leaving the cell drops them.
- A number that is no key highlights no row, even when a name holds it. Enter then writes the number.
- The count says `50+ matches` while more rows are left. The view never counts them all.
