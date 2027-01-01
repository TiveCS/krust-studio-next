# Structure

The Structure view of a table lists its columns, and a column's type, default, key and foreign key change from its own row: one click on the cell opens a popover beside it. Everything is a draft until Review SQL.

## Sub-features

- `st-fk-add` points a column at a `PRIMARY KEY` or `UNIQUE` column of another table, sets its rules, and counts the rows without a match.
- `st-fk-composite` makes a key of several columns.
- `st-fk-change` changes and removes a key that the table has.
- `st-type` and `st-default` pick a listed value or take a typed one.
- `st-key` adds `INDEX`, `UNIQUE`, or an index with more columns.
- `st-review` shows the SQL and applies it.
- `st-rows` keeps the pending changes to rows through an apply, and asks when one of them has no place left.

## How to get to it (user POV)

- Open a table and click Structure in its toolbar.
- Click a cell under Type, Default, Key or Foreign key. Or select a cell and press Enter or F2.
- Double-click a name, a comment or a Nullable cell.
- Add index is in the toolbar of the Indexes section too.

## Driving it with krustctl

Preconditions: the baseline.

- **Make the tables.** Orders, with one row that has no zone and one that has no warehouse. `krustctl pg "drop table if exists verify_st_orders, verify_st_tax_zones, verify_st_shipping_zones, verify_st_zones, verify_st_customers, verify_st_warehouses; drop type if exists verify_st_tier; create type verify_st_tier as enum ('standard', 'gold'); create table verify_st_zones(id int primary key, name text); insert into verify_st_zones values (1, 'north'), (2, 'south'); create table verify_st_shipping_zones(id int primary key); create table verify_st_tax_zones(code varchar(8) primary key); create table verify_st_customers(id bigint primary key, name text); insert into verify_st_customers values (1, 'Dewi'); create table verify_st_warehouses(id int, region int, primary key (id, region)); insert into verify_st_warehouses values (1, 10)"` `krustctl pg "create table verify_st_orders(id bigint primary key, customer_id bigint not null references verify_st_customers(id) on delete restrict, customer_email varchar(255) not null unique, tier varchar(20), phone varchar(32), zone_id int, warehouse_id int, region int, placed_at timestamptz, note text); create index on verify_st_orders(customer_id); insert into verify_st_orders values (1, 1, 'a@mail.test', 'gold', null, 1, 1, 10, now(), null), (2, 1, 'b@mail.test', 'gold', null, 9, 1, 99, now(), null)"`
- **Open Structure.** `krustctl click verify-postgres --role "page tab"` `krustctl click verify_st_orders --role "tree item"` `krustctl wait "2 rows"` `krustctl click Structure` `krustctl wait "verify_st_customers.id RESTRICT" --role "table cell"`
- **Set a foreign key.** One click opens the search with the likely table first. Another type is flagged and last. Enter drafts the key. `krustctl click "Foreign key of zone_id"` `krustctl type st_` `krustctl wait "7 PRIMARY KEY or UNIQUE columns"` `krustctl shot structure-foreign-key-search` `krustctl key Return` `krustctl wait "1 change"` `krustctl wait "public.verify_st_zones.id" --role "push button"` `krustctl wait "1 row has no match in verify_st_zones"`
- **Set its rule.** Each rule says what it does. `krustctl click "ON DELETE NO ACTION"` `krustctl wait "SET DEFAULT" --role "list item"` `krustctl shot structure-on-delete` `krustctl click "SET NULL" --role "list item"` `krustctl wait "ON DELETE SET NULL"` `krustctl shot structure-foreign-key-set` `krustctl key Escape` `krustctl wait "ON DELETE SET NULL" --gone` `krustctl wait "verify_st_zones.id SET NULL" --role "table cell"`
- **Set a key of two columns.** Our column of the same name fills the second pair, and the key shows on both rows. `krustctl click "Foreign key of warehouse_id"` `krustctl type warehouses` `krustctl wait "1 PRIMARY KEY or UNIQUE column"` `krustctl key Return` `krustctl wait "1 row has no match in verify_st_warehouses"` `krustctl wait "verify_st_warehouses.region NO ACTION" --role "table cell"` `krustctl shot structure-composite-key` `krustctl key Escape`
- **Change a key the table has.** It is one change. `krustctl click "Foreign key of customer_id"` `krustctl click "ON DELETE RESTRICT"` `krustctl click CASCADE --role "list item"` `krustctl wait "3 changes"` `krustctl key Escape`
- **Pick and type a type.** The database's own enum is in the list, and a type that is not listed is taken as typed. `krustctl click "Type of tier"` `krustctl type st_tier` `krustctl click verify_st_tier --role "list item"` `krustctl wait verify_st_tier --role "table cell"` `krustctl click "Type of phone"` `krustctl wait "character varying(32)" --role "list item"` `krustctl shot structure-type` `krustctl type "varchar(40)"` `krustctl wait "Use varchar(40)" --role "list item"` `krustctl key Return` `krustctl wait "varchar(40)" --role "table cell"`
- **Pick a default.** `krustctl click "Default of placed_at"` `krustctl wait CURRENT_TIMESTAMP --role "list item"` `krustctl shot structure-default` `krustctl key Return` `krustctl wait CURRENT_TIMESTAMP --role "table cell"`
- **Add an index from the Key cell.** The column is the first chip. `krustctl click "Key of note"` `krustctl wait "Index with more columns…"` `krustctl click "Index with more columns…"` `krustctl wait "1 note"` `krustctl type region` `krustctl key Return` `krustctl wait "2 region"` `krustctl type zone` `krustctl shot structure-add-index` `krustctl click "Add index"` `krustctl wait "2 region" --gone` `krustctl wait "7 changes"`
- **Review and apply.** The keys run last. The rows without a match go first, past krust. `krustctl pg "delete from verify_st_orders where id = 2"` `krustctl key ctrl+s` `krustctl wait "Review 7 structure changes"` `krustctl shot structure-review` `krustctl click "Apply 7 changes"` `krustctl wait "7 changes" --gone` `krustctl pg "select string_agg(pg_get_constraintdef(oid), '; ' order by conname) from pg_constraint where conrelid = 'verify_st_orders'::regclass and contype = 'f'" --is "FOREIGN KEY (customer_id) REFERENCES verify_st_customers(id) ON DELETE CASCADE; FOREIGN KEY (warehouse_id, region) REFERENCES verify_st_warehouses(id, region); FOREIGN KEY (zone_id) REFERENCES verify_st_zones(id) ON DELETE SET NULL"` `krustctl pg "select string_agg(format_type(atttypid, atttypmod), ', ' order by attnum) from pg_attribute where attrelid = 'verify_st_orders'::regclass and attname in ('tier', 'phone')" --is "verify_st_tier, character varying(40)"` `krustctl pg "select indexdef like '%(note, region)' from pg_indexes where indexname = 'verify_st_orders_note_region_idx'" --is t`
- **Remove a key without the mouse.** Enter opens the key of the selected cell, and Up from the first control does not leave the popover. `krustctl click "Foreign key of zone_id"` `krustctl wait "Remove foreign key"` `krustctl key Escape` `krustctl wait "Remove foreign key" --gone` `krustctl key Return` `krustctl wait "Remove foreign key"` `krustctl key Up` `krustctl key Down` `krustctl wait "Remove foreign key"` `krustctl click "Remove foreign key"` `krustctl wait "1 change"` `krustctl wait "verify_st_zones.id SET NULL" --role "table cell" --gone` `krustctl key ctrl+z` `krustctl wait "verify_st_zones.id SET NULL" --role "table cell"`
- **Keep a change to a row.** Typing in a cell and a click on Structure keep the text. The change follows the column to its new name. `krustctl click Data` `krustctl click a@mail.test --role "table cell" --double` `krustctl key ctrl+a` `krustctl type "c@mail.test"` `krustctl click Structure` `krustctl click customer_email --role "table cell" --double` `krustctl key ctrl+a` `krustctl type email` `krustctl key Return` `krustctl key ctrl+s` `krustctl click "Apply 1 change"` `krustctl wait "Apply 1 change" --gone` `krustctl click Data` `krustctl wait "Sort by email"` `krustctl wait c@mail.test --role "table cell"` `krustctl wait "1 change"` `krustctl shot structure-row-kept`
- **Delete the column it is in.** Apply asks. Cancel leaves both. `krustctl click Structure` `krustctl click email --role "table cell" --right` `krustctl click "Delete column"` `krustctl key ctrl+s` `krustctl click "Apply 1 change"` `krustctl wait "Discard 1 change to verify_st_orders?"` `krustctl shot structure-row-asks` `krustctl click Cancel --nth -1` `krustctl key Escape` `krustctl click Data` `krustctl click "Review & apply"` `krustctl click "Apply 1 change"` `krustctl wait "Review & apply" --gone` `krustctl pg "select email from verify_st_orders" --is c@mail.test`
- **Clean up.** `krustctl pg "drop table verify_st_orders, verify_st_tax_zones, verify_st_shipping_zones, verify_st_zones, verify_st_customers, verify_st_warehouses; drop type verify_st_tier"`

## Gotchas

- In Type and Default, Enter takes the text as typed unless it is a listed option. Press Down, or click, for an option that only contains the text.
- The cells that open a popover are also buttons named after their column, such as `Foreign key of zone_id`. An empty cell has no other name.
- A change of a key that the table has is one change. With another type for one of its columns it is a delete and an add, and Undo on either takes both back.
- Apply reads the table once more. When `krustctl pg` changed a column or key that the drafts change too, the first Apply runs nothing and says so, and the second one goes on.
- The search lists only the schemas that the connection shows, and reads their keys once, on its first use.
- `verify_st_…` tables from a run that failed stay in the search of other runs. Clean up by hand.
