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

logbook keeps what it says itself in the same way, about `stationmaster::component/logbook`; that it cannot store lines it
only says on standard error. stationmaster is a component too, and logbook knows its lines by the `public_key` of the
config.

| Request | |
|---|---|
| `GET /v1/tenants/{tenant}/lines` | the newest lines of the tenant that match, oldest of them first |
| `GET /v1/lines` | lines about the installation |
| `GET /v1/tenants/{tenant}/lines/about` | what has lines, and since when |
| `GET /v1/tenants/{tenant}/lines/usage` | used today, the allowance, the disk used, and lines dropped |
| `POST /v1/tenants/{tenant}/lines/delete` | [removes lines](#delete-lines), such as ones with a password |

| Parameter | Example | |
|---|---|---|
| `about` | `function/resize` | one thing, or a start of names before `*` |
| `since`, `until` | `1h`, `2026-12-30T15:04:05Z` | default: from an hour ago |
| `text` | `timeout` | lines that contain this, as it is |
| `level`, `call`, `trace`, `event` | | exactly this |
| `limit` | `200` | at most 1,000 |
| `follow` | | go on with the lines that come; not with `until` |

Seeing what was used needs `logbook:SearchLines` on `logbook:<tenant>:usage`, which `admin` and `developer` cover.

A tenant that is deleted in stationmaster has its lines removed, and no more of them are taken.

### Delete lines

```sh
curl -X POST -H "Marshalyard-Token: $TOKEN" \
  "http://localhost:8030/v1/tenants/shop/lines/delete?about=function/resize&since=10m&until=2026-12-30T15:05:00Z"
```

All of `about`, `since` and `until` have to be said, and `about` is one thing. It takes `logbook:DeleteLines` on it,
which `admin` covers. The lines are written out of the files, and are not taken again if the sender sends them again.
logbook writes down who deleted how many, on standard error and among the lines of that thing.

A password that was printed still has to be changed: someone may have read it, and it can be in `docker logs`, in a
backup with logs, or in a file that logbook set aside as damaged. A line that was on its way arrives afterwards, so look
again.

### Limits

Each tenant has 100 MiB of text a day, of which one function may use half and a tenth is kept for errors. Above that,
lines are dropped until midnight UTC, and one line says so. A tenant can have lines of 1,000 things, 1 GiB on disk and
7 days; everything together 5 GiB. [logbook.example.yaml](logbook.example.yaml) says how to change these. The counts of
dropped lines start again with logbook.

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
