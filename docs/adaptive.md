# Adaptive Testing

`dimmscope run --adaptive` lets past results on *this* machine choose which
pattern to run. Everything is local. Nothing is uploaded.

## Algorithm

Each pattern is an arm of a **UCB1** bandit:

```
score = error_rate(pattern) + sqrt(2 * ln(total_runs) / runs(pattern))
```

- Patterns that have never run on this hardware are tried first.
- After that, patterns that found errors before score higher (exploitation),
  and rarely-run patterns get a bonus (exploration).

The candidate set is the pattern list from `--config` if one is given,
otherwise every built-in pattern. `--adaptive` cannot be combined with
`--pattern`.

## Hardware signature

History is grouped by:

- CPU brand string
- a stable FNV-1a hash of the installed DIMMs (manufacturer, part number,
  size, rated speed) from SMBIOS (`no-spd` if unavailable)
- configured memory speed in MT/s

Changing DIMMs or memory speed starts a fresh history.

## Database

SQLite, by default at `~/.dimmscope/runs.db` (override with `--db-path`).
There is one table, `run_records`: timestamp, hardware signature columns,
pattern id, pass/fail, error count, duration and a config hash. Each pattern
execution adds one row.

`dimmscope_adaptive::export_history_to_json` writes the history for one
hardware signature to a JSON file, for sharing manually.
