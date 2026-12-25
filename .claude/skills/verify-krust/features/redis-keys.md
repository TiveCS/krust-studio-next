# Redis keys

A user finds a key in the sidebar's `:` tree, reads and changes its value, and runs commands in a console. Changes apply at once.

## Sub-features

- `redis-open` opens a key from the tree.
- `redis-save` writes a new string value.
- `redis-console` runs a command and shows its reply.

## How to get to it (user POV)

- Choose the connection, open the folders of the key, and choose the key.
- Choose the `Command console` button in the sidebar header.

## Driving it with krustctl

Preconditions: the baseline.

- **Make a key.** A string, made past krust. `krustctl redis set verify:greeting hello --is OK`
- **Open the key.** Open its folder in the tree, then the key. `krustctl click verify-redis --role "page tab"` `krustctl click verify --role "tree item"` `krustctl click verify:greeting --role "tree item"` `krustctl wait "5 bytes"` `krustctl wait String`
- **Change the value.** Replace the text and save. `krustctl click "Empty string" --role entry` `krustctl key ctrl+a` `krustctl type "hello again"` `krustctl click "Save value"` `krustctl wait "11 bytes"` `krustctl redis get verify:greeting --is "hello again"` `krustctl shot redis-keys-saved`
- **Use the console.** Ask for a reply with more than one line. `krustctl click "Command console"` `krustctl wait Console --role "page tab"` `krustctl click "Enter a Redis command (e.g. PING, GET my:key)" --role entry` `krustctl type "mget verify:greeting verify:none"` `krustctl key Return` `krustctl wait "hello again" --part --role label` `krustctl tree --save redis-keys-console`
- **Clean up.** Delete the key. `krustctl redis del verify:greeting --is 1`

## Gotchas

- The console opens without the keyboard in its field. Click the field before typing.
- The tree reads keys once. A key made past krust after connecting shows only after `Reload keys`.
- An entry's name is its placeholder (`Empty string`). `krustctl tree` prints what it holds after `=`.
- `FLUSHDB` in the console runs without a question. The dev Redis is shared with the live tests.
