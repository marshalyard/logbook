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

One folder for each tenant, one for each day in it. Lines are appended to an open file, each with checksums. When that
reaches 8 MiB, or its day is over, it is sealed into a part: blocks of one thing's lines each, compressed with zstd,
with a [Bloom filter](https://en.wikipedia.org/wiki/Bloom_filter) for each block so that a search can skip it, and an
index at the end. A crash loses at most what the disk was not yet asked to keep. A damaged file is set aside, or the
damaged block skipped, and the answer says that lines are missing.

## How fast

`cargo test --release --test measure -- --ignored --nocapture` writes lines like a request log, in ten functions, seals
them and searches. `LINES=` says how many. On a Mac:

| | 200,000 lines, 12 MB of text | 7,000,000 lines, 425 MB of text |
|---|---|---|
| Lines taken in | 120,000 a second | 104,000 a second |
| On disk | 8 MB | 287 MB |
| One function's newest lines | 2 ms | 6 ms |
| A rare text in all of them | 18 ms | 0.65 s |

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), as you like.
