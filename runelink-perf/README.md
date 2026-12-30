# runelink-perf

Measures what users wait for on real hosts with a lot of data. It is a development tool and is never released.

```sh
make perf                         # this checkout compared to origin/main
make perf BASE=v0.9.0             # or to another commit
make perf PERF_ARGS="--only Send --statements"
```

It prints a Markdown table to quote in pull requests. `target/release/runelink-perf <host binary>...` measures any number of builds, and `--help` lists the options.

For each build, it starts two federated hosts on new databases, seeds them with [`seed.sql`](src/seed.sql), and drives them with the Rust client. Afterwards, it deletes the databases. They are created on the Postgres server that `DATABASE_URL` names, which must be local, since the tool connects to it without TLS. Its role must be able to create databases.

The hosts reach Postgres through a proxy that adds latency to every reply (`--latency`, 5 ms by default) and counts what the home host asks for:

- **Round trips** are how often the host waited on the database: for statements, for preparing statements new to a connection, and for pings of pooled connections. They barely vary between runs, unlike times, so compare them first.
- **Statements** are the queries and transaction commands alone. `--statements` lists them, which shows queries that run once per item.
- **Connections** are those it opened. The first statements on a new connection cost extra round trips.

**CPU** is the time the home host's process used for each operation, which limits how much it can handle at once. It doesn't include the database's. Like times, it varies with what else runs on the machine.

CPU time and counts include work that continues after the reply, such as returning connections to the pool and sending updates.

Operations that see a message end once every client that should get it has it. The rest end with the reply.

## Web client

`--serve` seeds the hosts and keeps them running, for `perf/run.mjs` in `runelink-demo-web`.
