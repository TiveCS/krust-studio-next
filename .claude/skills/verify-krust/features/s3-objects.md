# S3 objects

A user browses buckets and folders, uploads files, decides what happens to a name that is taken, copies a presigned URL, and deletes objects.

## Sub-features

- `s3-bucket` makes a bucket.
- `s3-upload` uploads files dropped on the folder, with progress in the activity tray.
- `s3-taken` asks Replace, Keep both or Skip.
- `s3-link` copies a presigned URL that works without the keys.
- `s3-delete` asks first, then deletes.

## How to get to it (user POV)

- Choose the connection, then a bucket or folder in the sidebar.
- Drop files on the folder, or choose `Upload`, then `Files…` or `Folder…`.
- Pick an object and use the details panel, the toolbar, the Delete key or the right-click menu.

## Driving it with krustctl

Preconditions: the baseline. No bucket is named `verify-objects`.

- **Make a bucket.** Choose `New bucket`, type a name, press Enter. `krustctl click verify-s3 --role "page tab"` `krustctl click "New bucket"` `krustctl type verify-objects` `krustctl key Return` `krustctl wait "Empty folder"`
- **Upload by drop.** Drag a file from another window onto the list. `printf 'one' > /tmp/verify-hello.txt` `krustctl drop Objects /tmp/verify-hello.txt` `krustctl wait verify-hello.txt --role "table row"` `krustctl s3 GET verify-objects/verify-hello.txt --is one`
- **Keep both.** Drop a file with the same name. `printf 'two' > /tmp/verify-hello.txt` `krustctl drop Objects /tmp/verify-hello.txt` `krustctl wait "verify-hello.txt already exists"` `krustctl shot s3-objects-taken` `krustctl click "Keep both"` `krustctl wait "verify-hello (1).txt" --role "table row"` `krustctl s3 GET "verify-objects/verify-hello (1).txt" --is two` `krustctl s3 GET verify-objects/verify-hello.txt --is one`
- **Look at an object.** Pick it; the details and a preview show. `krustctl click verify-hello.txt --role "table row"` `krustctl wait "3 B (3 bytes)"` `krustctl wait text/plain` `krustctl shot s3-objects-details`
- **Copy a presigned URL.** Open it without any key. `krustctl click "Copy link"` `krustctl wait Copied` `krustctl clip --is "$(krustctl clip)"` `printf '%s\n' "$(curl -s --noproxy '*' "$(krustctl clip)")" | grep -x one`
- **Delete.** Press Delete and confirm. `krustctl click verify-hello.txt --role "table row"` `krustctl key Delete` `krustctl wait "Delete verify-hello.txt?"` `krustctl click Delete --nth -1` `krustctl wait verify-hello.txt --role "table row" --gone` `krustctl s3 GET verify-objects/verify-hello.txt --status --is 404`
- **Clean up.** Remove the other object and the bucket past krust, which has no Delete bucket. `krustctl s3 DELETE "verify-objects/verify-hello (1).txt"` `krustctl s3 DELETE verify-objects`

## Gotchas

- `Upload` opens the system's file picker, which a bare X display does not have. Not verified here: the picker itself, for uploads and downloads.
- The toolbar and an open dialog both have a `Delete` button. `--nth -1` is the dialog's.
- An upload row and the activity tray show the same file name. Use `--role "table row"` for the list.
- The first drop comes right after a key press on purpose. krust once lost such a drop; `krustctl drop` then still says `dropped`, and only the next `wait` fails.
- MinIO keeps the bucket between runs. If the first step fails with `BucketAlreadyOwnedByYou`, run the clean up.
