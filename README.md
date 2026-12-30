# logbook

The logs of marshalyard: it keeps what functions and components write, and shows it to those who may read it.

It is being built, in the order that the [design](https://marshalyard.github.io/docs/design/logbook.html#delivery-order)
says. So far there is the store: writing, reading, and removing what is too old. Nothing sends lines to it yet.

## Read a store

```sh
logbook read <folder> shop              # the newest 1000 lines of the tenant
logbook read <folder> shop timeout      # those that contain `timeout`
logbook read <folder> --installation    # lines that belong to no tenant
```

It changes nothing, so it can be used beside the process that writes.

## The store

One folder for each tenant, one for each day in it, and in that a file that lines are appended to, each with checksums.
A crash loses at most what the disk was not yet asked to keep. A damaged file is set aside, and the lines before the
damage are kept. Compression and filters come next.

## How fast

`cargo test --release --test measure -- --ignored --nocapture` writes 200,000 lines, about 12 MB of text in ten
functions, and searches them. On a Mac, before compression:

| | |
|---|---|
| Lines taken in | 260,000 a second |
| On disk | 41 MB |
| One function's newest lines | 0.16 s |
| A rare text in all of them | 0.17 s |

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), as you like.
