# logbook

The logs of marshalyard: it keeps what functions and components write, and shows it to those who may read it.

It is being built, in the order that the [design](https://marshalyard.github.io/docs/design/logbook.html#delivery-order)
says. So far it stores lines, takes them in from components and answers questions about them. roundhouse sends what functions print.

## Run

```sh
logbook run logbook.example.yaml
```

[logbook.example.yaml](logbook.example.yaml) has every setting.

Components send their lines to `POST /v1/logs`, as [OpenTelemetry's logs](https://opentelemetry.io/docs/specs/otlp/)
in JSON. telegraph does so when told where logbook is. With stationmaster, a component writes only about itself and the
things that it owns.

| Request | |
|---|---|
| `GET /v1/tenants/{tenant}/lines` | the newest lines of the tenant that match, oldest of them first |
| `GET /v1/lines` | lines about the installation |
| `GET /v1/tenants/{tenant}/lines/about` | what has lines, and since when |

| Parameter | Example | |
|---|---|---|
| `about` | `function/resize` | one thing, or a start of names before `*` |
| `since`, `until` | `1h`, `2026-12-30T15:04:05Z` | default: from an hour ago |
| `text` | `timeout` | lines that contain this, as it is |
| `level`, `call`, `trace`, `event` | | exactly this |
| `limit` | `200` | at most 1,000 |
| `follow` | | go on with the lines that come; not with `until` |

With `follow`, the answer goes on with each line as it is stored, and an empty line every 15 s shows that the
connection lives. It ends if the permission to read is taken away. A follower that reads too slowly gets a line that says
how many are missing. At most 10 follow a tenant at once, and 100 in all; more get `429`.

Reading needs `logbook:SearchLines` on the thing itself, such as `roundhouse:shop:function/resize`. The answer is one JSON
object per line of text. The header `logbook-left-out` says that there are lines that you may not read, and
`logbook-incomplete` that some are missing because something is damaged.

## Read a store without the server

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
