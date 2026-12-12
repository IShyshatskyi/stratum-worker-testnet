# stratum-worker-testnet

Public **test-network packaging** for **stratum-worker** — the MIT Stratum V2 CPU
worker that connects to a published HCRN / Heaviest Chain Rule pool.

> **This is not Filament.** Do not look for miner binaries under
> [`filament-testnet/releases`](https://github.com/IShyshatskyi/filament-testnet/releases).
> Filament-testnet is the light-client packaging repo only.

## Quick start (test the GitHub Release)

Works on **macOS x86_64** and **Linux x86_64** (Apple Silicon: use Rosetta, a Linux VM, or build from source).
The release also has **Linux aarch64**, **Android aarch64** (Termux) and **Windows x86_64** binaries.

Run every step in the **same directory**. The `.sha256` files name the binary beside them (not under `/tmp`).

### 1. Download, verify, and smoke-test the binary

Paste the **whole** block (download through smoke). Stopping after `shasum …: OK` is not enough — the smoke lines prove the binary runs.

Blocks below contain **no `#` comments** — default macOS zsh often has interactive comments off, so pasted `# … (…)` lines become commands and explode on parentheses.

**macOS Intel (or Rosetta):**

After `file`, expect `Mach-O 64-bit executable x86_64`. Smoke should print `Connecting to 127.0.0.1:1` then `Connection refused` (no live pool). Uses background + `sleep`/`kill` so stock macOS needs no GNU `timeout`. Do **not** set `WALLET_ADDRESS` here — the all-`a` placeholder is refused so it cannot be left mining by mistake.

```bash
curl -fsSL -O https://github.com/IShyshatskyi/stratum-worker-testnet/releases/download/v0.1.2-testnet-R1/stratum-worker-darwin-x86_64
curl -fsSL -O https://github.com/IShyshatskyi/stratum-worker-testnet/releases/download/v0.1.2-testnet-R1/stratum-worker-darwin-x86_64.sha256
shasum -a 256 -c stratum-worker-darwin-x86_64.sha256
chmod +x stratum-worker-darwin-x86_64
BIN=./stratum-worker-darwin-x86_64
file "$BIN"
POOL_ENDPOINT=127.0.0.1:1 \
WORKER_NAME=smoke RUST_LOG=info \
  "$BIN" &
SMOKE_PID=$!
sleep 2
kill "$SMOKE_PID" 2>/dev/null || true
wait "$SMOKE_PID" 2>/dev/null || true
```

**Linux x86_64:**

After `file`, expect `ELF 64-bit LSB executable, x86-64`. Same smoke behaviour as macOS.

```bash
curl -fsSL -O https://github.com/IShyshatskyi/stratum-worker-testnet/releases/download/v0.1.2-testnet-R1/stratum-worker-linux-x86_64
curl -fsSL -O https://github.com/IShyshatskyi/stratum-worker-testnet/releases/download/v0.1.2-testnet-R1/stratum-worker-linux-x86_64.sha256
sha256sum -c stratum-worker-linux-x86_64.sha256
chmod +x stratum-worker-linux-x86_64
BIN=./stratum-worker-linux-x86_64
file "$BIN"
POOL_ENDPOINT=127.0.0.1:1 \
WORKER_NAME=smoke RUST_LOG=info \
  "$BIN" &
SMOKE_PID=$!
sleep 2
kill "$SMOKE_PID" 2>/dev/null || true
wait "$SMOKE_PID" 2>/dev/null || true
```

### 2. Get a pool endpoint

A pool endpoint exists only while a public test round is running. It is shown on the website
([Testnet → Mine](https://hcrn.net/Testnet.html#mine)) and on the Mine card of the [testnet hub](https://portal.hcrn.net).

You need that real TCP address as a literal `IP:port` (IPv4 such as `203.0.113.10:3436`, or bracketed IPv6 such as `[2001:db8::1]:3436`). `POOL_ENDPOINT` must be `IP:port`; DNS hostnames are rejected. This is **not** an `http://` URL. Do **not** paste the word `HOST` — that is a placeholder and the worker will reject it.

### 3. Mine against the published pool

`WALLET_ADDRESS` is a 32-byte recipient (`0x` + 64 hex) — use your Filament / portal address, not the smoke placeholder. The pool pays that wallet when the round enables `coinbase_pays_worker_wallet`. Optional `MAX_TARGET=248` matches CPU named-net share display (does not change PoW search). `THREADS` defaults to all CPUs if omitted.

In the same shell (or any new terminal after `cd` to the download dir and `BIN=./stratum-worker-…`), set the published endpoint (example shape only — use the real literal `IP:port` from the Mine page; DNS hostnames are rejected):

```bash
export WALLET_ADDRESS=0xYOUR_64_HEX_RECIPIENT
export POOL_ENDPOINT=203.0.113.10:3436
export WORKER_NAME=laptop-1
export THREADS=2
export LOG_INTERVAL_SECS=30
export RUST_LOG=info
export MAX_TARGET=248

"$BIN"
```

To change only the wallet later in that shell: `export WALLET_ADDRESS=0x…` then run `"$BIN"` again.

Healthy startup looks like:

```text
Connecting to 203.0.113.10:3436 as worker '0x….laptop-1'
Connected — channel_id=…
First job received — job_id=…
{"hashrate_hps":…,"shares_submitted":…,"total_hashes":…}
```

Leave it running. Tip height on the published Keystone/explorer should advance while you hash.

### 4. Build from source (optional)

```bash
git clone https://github.com/IShyshatskyi/stratum-worker-testnet.git
cd stratum-worker-testnet
cargo build --release
export POOL_ENDPOINT=203.0.113.10:3436
export WALLET_ADDRESS=0xYOUR_64_HEX_RECIPIENT
export WORKER_NAME=rig-1
./target/release/stratum-worker
```

Prefer building in a VM/container you control if you do not trust a prebuilt binary yet.

## Status

| Item | State |
|------|--------|
| GitHub Releases | [`v0.1.2-testnet-R1`](https://github.com/IShyshatskyi/stratum-worker-testnet/releases/tag/v0.1.2-testnet-R1) — `darwin-x86_64`, `linux-x86_64` (+ `.sha256`) |
| Pool endpoint | [Testnet → Mine](https://hcrn.net/Testnet.html#mine) or the [testnet hub](https://portal.hcrn.net), while a round is live |
| Sync from private monorepo | `./scripts/sync_stratum_worker_public.sh` (maintainers) |

## Sync from the private monorepo (maintainers)

Same pattern as [`filament-testnet`](https://github.com/IShyshatskyi/filament-testnet)
`scripts/sync_filament_public.sh`: run **inside this public clone**, and pass the path to
a local private monorepo checkout that contains `tools/stratum-worker/`.

```bash
MONOREPO=/absolute/path/to/private-monorepo

./scripts/sync_stratum_worker_public.sh --status  "$MONOREPO"
./scripts/sync_stratum_worker_public.sh --dry-run "$MONOREPO"
./scripts/sync_stratum_worker_public.sh --apply   "$MONOREPO"

./scripts/check_public_boundary.sh
```

Optional: copy `scripts/local/upstream.env.example` → `scripts/local/upstream.env` and set the
monorepo path there so you can omit the argument.

What `--apply` does:

1. `rsync` `<monorepo>/tools/stratum-worker/` → this repo root
2. Restores packaging overlays (`README.md`, `scripts/`, `LICENSE`, …) from `keep_public.txt`
3. Writes `VERSION` with the upstream commit sha
4. Runs `check_public_boundary.sh` and an advisory `cargo check`

## Releases

Maintainers cut GitHub Release assets from a musl (Linux) / macOS Intel build of
`tools/stratum-worker`. Generate checksums with **basename** paths so `shasum -c`
works in the download directory:

```bash
shasum -a 256 stratum-worker-darwin-x86_64 | awk '{print $1"  stratum-worker-darwin-x86_64"}' \
  > stratum-worker-darwin-x86_64.sha256
```

Do **not** embed absolute paths such as `/tmp/...` in the `.sha256` files.
