// tools/stratum-worker/src/job.rs
//
// SP-18 / CB-7 (Stratum_Extranonce_Binding_Plan.md §6) — Job state:
// NewMiningJob + SetNewPrevHash handling.
//
// CB-4 widened `NewMiningJob`'s wire shape from a single fixed 32-byte
// `merkle_root` to `coinbase_prefix`/`coinbase_suffix` (the `coinb1`/`coinb2`
// split around the extranonce splice point, CB-9) plus `aux_hash` (the
// one-entry `merkle_branch` sibling) and a `clean_jobs` flag. This module is
// this crate's own independent parser/builder for that format — deliberately
// separate from the pool's `StrV2Reader`/`NewMiningJob` (this crate has zero
// dependency on `common-types`/`shisha-core`, see the plan's finding in
// §7) — kept in lockstep with `src/mining_pool/stratum/v2/messages.rs`'s
// encode by hand, verified via a shared byte fixture (CB-T3/CB-T9), not a
// shared function call.

use crate::pow_loop::sha256d;

/// Current mining job from the pool.
#[derive(Debug, Clone, Default)]
pub struct Job {
    pub job_id:    u32,
    pub version:   u32,
    pub prev_hash: [u8; 32],
    /// `coinb1` — fixed bytes before the extranonce splice point (CB-9).
    pub coinbase_prefix: Vec<u8>,
    /// `coinb2` — fixed bytes after the extranonce splice point (CB-9).
    pub coinbase_suffix: Vec<u8>,
    /// The one-entry `merkle_branch` sibling (plan §3.1) — opaque to this
    /// worker; folded into `commitment_hash` via `SHA256d(coinbase_hash ‖
    /// aux_hash)`.
    pub aux_hash: [u8; 32],
    /// `true`: this job's own `NewMiningJob` supersedes all prior in-flight
    /// work (a real beacon-tip change). `false`: only `aux_hash` moved —
    /// safe to finish the current nonce batch before switching (plan §6.2).
    /// Not yet consumed by the mining loop's own scheduling (still resets
    /// eagerly, see `main.rs`) — parsed and available for that follow-up.
    pub clean_jobs: bool,
    pub target:    [u8; 32],
    /// Pool-assigned extranonce1 (4 bytes LE), fixed for the session.
    pub extranonce_prefix: [u8; 4],
    /// Miner-rolled extranonce2 — always `0` until local rolling is
    /// implemented (plan §6.1/§6.2); wired through `build_header` already so
    /// that landing real rolling later doesn't need another header-path change.
    pub extranonce2: u32,
    /// Unix ntime from SetNewPrevHash (for share submit + roll bounds).
    pub ntime:     u32,
    /// Opaque consensus header work field (compact rBits) from SetNewPrevHash.
    pub header_bits: u32,
    /// Beacon delta (1/256 s) — bytes [68..72] of the 80-byte PoW header.
    pub delta:     i32,
    /// `job_id` carried by the most recent `SetNewPrevHash` — the job this
    /// prev_hash/ntime/header_bits/delta snapshot actually belongs to.
    prev_hash_job_id: u32,
    has_job_id:    bool,
    has_prev_hash: bool,
    /// `job_id` of the last job the caller was told is ready (via
    /// `take_if_newly_ready`). `None` until the first job ever completes.
    /// See that method's own doc comment for why this exists.
    last_notified_job_id: Option<u32>,
}

impl Job {
    pub fn has_prev_hash(&self) -> bool { self.has_prev_hash }
    pub fn has_job_id(&self)    -> bool { self.has_job_id }

    /// True once we hold a `prev_hash`/`delta`/`header_bits` snapshot that was
    /// actually announced *for this job's own `job_id`* — not merely a
    /// stale snapshot left over from a previous job.
    ///
    /// A bare `has_prev_hash()` is not sufficient: it is a sticky flag that,
    /// once set by an earlier job's `SetNewPrevHash`, stays true forever —
    /// so a `NewMiningJob` arriving without its own paired `SetNewPrevHash`
    /// (e.g. a heartbeat re-broadcast racing the tip-change broadcast) would
    /// be accepted as "ready" while mining against the *previous* job's
    /// prev_mmr_root/delta, producing a header the pool can never validate.
    pub fn is_ready(&self) -> bool {
        self.has_job_id && self.has_prev_hash && self.prev_hash_job_id == self.job_id
    }

    /// True the first time `self` becomes ready *for a `job_id` the caller
    /// hasn't already been told about* — false on every subsequent call for
    /// the same `job_id`, even though `is_ready()` itself stays true.
    ///
    /// `JobBroadcaster` re-sends the pool's current job on every ~60ms
    /// heartbeat tick, not just on a real tip change (`new_prev_hash=false`
    /// re-broadcasts). Each such re-broadcast is a genuine `NewMiningJob`
    /// frame carrying the *same* `job_id`/fields as before — merging it is a
    /// no-op, but plain `is_ready()` can't tell "still ready" from "just
    /// became ready," so a caller that resets its nonce search on `true`
    /// (matching `poll_job_updates`'/`submit_share`'s own contract) would
    /// reset on every single heartbeat repeat. Under a near-trivial PoW
    /// target that repeat rate can be every share submission, trapping the
    /// worker mining nonce 0 over and over and never making real progress —
    /// found via the E3 crash-recovery dry-run once `submit_share`'s own
    /// drain loop (which runs once per share, not once per batch) started
    /// hitting this far more often than `poll_job_updates` ever did.
    pub fn take_if_newly_ready(&mut self) -> bool {
        if !self.is_ready() {
            return false;
        }
        if self.last_notified_job_id == Some(self.job_id) {
            return false;
        }
        self.last_notified_job_id = Some(self.job_id);
        true
    }

    /// Merge a `NewMiningJob` payload into this job (keeps prev_hash / target).
    pub fn merge_new_mining_job(
        &mut self,
        data: &[u8],
        extranonce_prefix: &[u8; 4],
    ) -> anyhow::Result<()> {
        let j = Self::from_new_mining_job(data, extranonce_prefix)?;
        self.job_id = j.job_id;
        self.version = j.version;
        self.coinbase_prefix = j.coinbase_prefix;
        self.coinbase_suffix = j.coinbase_suffix;
        self.aux_hash = j.aux_hash;
        self.clean_jobs = j.clean_jobs;
        self.extranonce_prefix = j.extranonce_prefix;
        self.has_job_id = true;
        Ok(())
    }

    /// Parse a `NewMiningJob` payload (CB-4 wire shape).
    ///
    /// Layout: channel_id(u32) + job_id(u32) + future_job(u8) + version(u32)
    ///         + version_rolling_allowed(u8) + coinbase_prefix(1-byte len + N)
    ///         + coinbase_suffix(1-byte len + M) + aux_hash(32) + clean_jobs(u8)
    pub fn from_new_mining_job(
        data:             &[u8],
        extranonce_prefix: &[u8; 4],
    ) -> anyhow::Result<Self> {
        let mut pos = 0usize;

        let take = |data: &[u8], pos: &mut usize, n: usize| -> anyhow::Result<Vec<u8>> {
            if *pos + n > data.len() {
                anyhow::bail!(
                    "NewMiningJob payload truncated: need {} bytes at offset {}, have {}",
                    n, pos, data.len()
                );
            }
            let out = data[*pos..*pos + n].to_vec();
            *pos += n;
            Ok(out)
        };

        let _channel_id = u32::from_le_bytes(take(data, &mut pos, 4)?.try_into().unwrap());
        let job_id      = u32::from_le_bytes(take(data, &mut pos, 4)?.try_into().unwrap());
        let _future_job = take(data, &mut pos, 1)?[0] != 0;
        let version     = u32::from_le_bytes(take(data, &mut pos, 4)?.try_into().unwrap());
        let _version_rolling_allowed = take(data, &mut pos, 1)?[0] != 0;

        let prefix_len = take(data, &mut pos, 1)?[0] as usize;
        let coinbase_prefix = take(data, &mut pos, prefix_len)?;

        let suffix_len = take(data, &mut pos, 1)?[0] as usize;
        let coinbase_suffix = take(data, &mut pos, suffix_len)?;

        let aux_hash_bytes = take(data, &mut pos, 32)?;
        let mut aux_hash = [0u8; 32];
        aux_hash.copy_from_slice(&aux_hash_bytes);

        let clean_jobs = take(data, &mut pos, 1)?[0] != 0;

        let mut job = Self::default();
        job.job_id            = job_id;
        job.version           = version;
        job.coinbase_prefix   = coinbase_prefix;
        job.coinbase_suffix   = coinbase_suffix;
        job.aux_hash          = aux_hash;
        job.clean_jobs        = clean_jobs;
        job.extranonce_prefix = *extranonce_prefix;
        job.extranonce2       = 0;
        job.has_job_id        = true;
        // All-ones target until SetTarget arrives.
        job.target = [0xFF; 32];
        Ok(job)
    }

    /// Apply a `SetNewPrevHash` payload.
    /// Layout: channel_id(u32) + job_id(u32) + prev_hash(32) + min_ntime(u32)
    ///         + header_bits(u32) + delta(i32)
    pub fn set_prev_hash_from_msg(&mut self, data: &[u8]) {
        if data.len() < 52 {
            return;
        }
        // The pool tags SetNewPrevHash with the same wire job_id as the
        // NewMiningJob it belongs to (see job_broadcaster.rs) — record it so
        // `is_ready()` can verify this prev_hash actually corresponds to the
        // job currently held, instead of trusting a sticky "we've seen *some*
        // prev_hash at some point" flag.
        self.prev_hash_job_id = u32::from_le_bytes(data[4..8].try_into().unwrap());
        self.prev_hash.copy_from_slice(&data[8..40]);
        self.ntime = u32::from_le_bytes(data[40..44].try_into().unwrap());
        self.header_bits = u32::from_le_bytes(data[44..48].try_into().unwrap());
        self.delta = i32::from_le_bytes(data[48..52].try_into().unwrap());
        self.has_prev_hash = true;
    }

    /// Build the mining-facing coinbase bytes: `coinb1 ‖ extranonce1 ‖
    /// extranonce2 ‖ coinb2` (plan §3.3/§6.1).
    fn coinbase_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            self.coinbase_prefix.len() + 8 + self.coinbase_suffix.len(),
        );
        out.extend_from_slice(&self.coinbase_prefix);
        out.extend_from_slice(&self.extranonce_prefix);
        out.extend_from_slice(&self.extranonce2.to_le_bytes());
        out.extend_from_slice(&self.coinbase_suffix);
        out
    }

    /// `coinbase_hash` — leaf 0 of the two-leaf SHA256d commitment (plan §3.1).
    /// Recomputed from `coinbase_prefix`/`coinbase_suffix`/`extranonce_prefix`/
    /// `extranonce2` every call; cheap relative to the nonce search that
    /// follows it, and only needs to change when `extranonce2` rolls or a new
    /// job arrives — no caching implemented yet (correctness first).
    pub fn coinbase_hash(&self) -> [u8; 32] {
        sha256d(&self.coinbase_bytes())
    }

    /// `commitment_hash` — the parent of the two-leaf tree, `SHA256d(coinbase_hash
    /// ‖ aux_hash)`, placed into the header's merkle-root slot.
    pub fn commitment_hash(&self) -> [u8; 32] {
        let coinbase_hash = self.coinbase_hash();
        let mut preimage = [0u8; 64];
        preimage[0..32].copy_from_slice(&coinbase_hash);
        preimage[32..64].copy_from_slice(&self.aux_hash);
        sha256d(&preimage)
    }

    /// Build the 80-byte SHA-256d miner header for a given `nonce`.
    ///
    /// Matches `BeaconBlockCandidateHeader::serialize_for_mining`:
    ///   version(4) + prev_mmr_root(32) + commitment_hash(32) + delta(4) + bits(4) + nonce(4)
    ///
    /// The 80-byte layout itself is unchanged by CB-4 (plan §1.1) — only how
    /// `commitment_hash` gets computed changed (§3.1), from a single wire
    /// value to this two-leaf combine.
    pub fn build_header(&self, nonce: u32) -> [u8; 80] {
        let mut hdr = [0u8; 80];
        hdr[0..4].copy_from_slice(&self.version.to_le_bytes());
        hdr[4..36].copy_from_slice(&self.prev_hash);
        hdr[36..68].copy_from_slice(&self.commitment_hash());
        hdr[68..72].copy_from_slice(&self.delta.to_le_bytes());
        hdr[72..76].copy_from_slice(&self.header_bits.to_le_bytes());
        hdr[76..80].copy_from_slice(&nonce.to_le_bytes());
        hdr
    }

    /// True when `hash < target` (big-endian byte order, same as the pool server).
    pub fn hash_meets_target(&self, hash: &[u8; 32]) -> bool {
        for i in 0..32 {
            if hash[i] < self.target[i] {
                return true;
            }
            if hash[i] > self.target[i] {
                return false;
            }
        }
        false
    }

    /// Hex of the Stratum share target currently enforced (`OpenChannel.Success`
    /// / `SetTarget`). Same byte order the worker compares hashes against.
    pub fn share_target_hex(&self) -> String {
        hex::encode(self.target)
    }

    /// Pool-style difficulty scalar for logs: `⌊max_target / share_target⌋`
    /// against the network's real ceiling (genesis `beacon.max_target`, see
    /// [`MaxTarget`]) — the inverse of Kameniar's
    /// `pool_target_from_difficulty` (`target = max_target / D`). Not
    /// Bitcoin's `2^256/target` display. Distinct from `header_bits` (chain
    /// work / rBits on the 80-byte header). Display only: the PoW search
    /// compares hashes against the raw `target` bytes, never this scalar.
    pub fn share_difficulty(&self, max_target: &MaxTarget) -> u64 {
        difficulty_vs_max_target(&self.target, max_target.as_bytes())
    }
}

/// `⌊max_target / target⌋`, saturating to `u64::MAX`, minimum 1 when
/// target ≥ max_target. Both values are big-endian u256.
pub fn difficulty_vs_max_target(target: &[u8; 32], max_target: &[u8; 32]) -> u64 {
    if target.iter().all(|&b| b == 0) {
        return u64::MAX;
    }
    if target.as_slice() >= max_target.as_slice() {
        return 1;
    }
    // Binary search q in 1..=u64::MAX such that q * target <= max_target.
    let mut lo = 1u64;
    let mut hi = u64::MAX;
    while lo < hi {
        let mid = lo + (hi - lo + 1) / 2;
        if mul_u256_u64_le(target, mid, max_target) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// True iff `factor * den` (big-endian u256) fits in 256 bits and is ≤ `num`.
fn mul_u256_u64_le(den: &[u8; 32], factor: u64, num: &[u8; 32]) -> bool {
    let mut out = [0u8; 32];
    let mut carry = 0u128;
    for i in (0..32).rev() {
        let v = den[i] as u128 * factor as u128 + carry;
        out[i] = (v & 0xff) as u8;
        carry = v >> 8;
    }
    if carry != 0 {
        return false;
    }
    out.as_slice() <= num.as_slice()
}

/// Network PoW ceiling: the chain's genesis `beacon.max_target`, the same
/// value Kameniar divides by when it turns a scalar difficulty into the
/// 256-bit share target it sends (`pool_target_from_difficulty`:
/// `target = max_target / D`). The pool does not put this value on the wire
/// (the SV2 `SetTarget.max_target` / `OpenChannel.Success.target` fields
/// carry the per-channel *share* target, not the network ceiling), so the
/// worker is told it via the `MAX_TARGET` env var (`252`, `2^252`, or 64 hex
/// chars). Display only: the PoW search compares hashes against the pool's
/// raw 256-bit target and never uses this value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxTarget([u8; 32]);

impl MaxTarget {
    /// `GENESIS_MAX_TARGET_CPU` / devnet on main (2^244, owner, Nov 18 2026).
    pub const DEFAULT_LOG2: u32 = 244;

    /// `2^log2` as a big-endian u256. `log2` must be in `1..=255`.
    pub fn pow2(log2: u32) -> anyhow::Result<Self> {
        if !(1..=255).contains(&log2) {
            anyhow::bail!("max_target exponent must be in 1..=255, got {log2}");
        }
        let bit = log2 as usize;
        let mut b = [0u8; 32];
        b[31 - bit / 8] = 1u8 << (bit % 8);
        Ok(Self(b))
    }

    /// Parse `252`, `2^252`, or a 64-hex-char big-endian u256 (optional `0x`).
    pub fn parse(s: &str) -> anyhow::Result<Self> {
        let s = s.trim();
        if let Some(exp) = s.strip_prefix("2^") {
            let n: u32 = exp
                .trim()
                .parse()
                .map_err(|e| anyhow::anyhow!("parse max_target exponent {exp:?}: {e}"))?;
            return Self::pow2(n);
        }
        let hex_str = s.strip_prefix("0x").unwrap_or(s);
        if hex_str.len() == 64 {
            let v = hex::decode(hex_str)
                .map_err(|e| anyhow::anyhow!("parse max_target hex {hex_str:?}: {e}"))?;
            let mut b = [0u8; 32];
            b.copy_from_slice(&v);
            if b.iter().all(|&x| x == 0) {
                anyhow::bail!("max_target must be non-zero");
            }
            return Ok(Self(b));
        }
        let n: u32 = s.parse().map_err(|e| {
            anyhow::anyhow!(
                "max_target must be an exponent (e.g. 252 or 2^252) or 64 hex chars, got {s:?}: {e}"
            )
        })?;
        Self::pow2(n)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// `Some(n)` iff the value is exactly `2^n`.
    pub fn log2_exact(&self) -> Option<u32> {
        let mut found = None;
        for (i, &byte) in self.0.iter().enumerate() {
            if byte == 0 {
                continue;
            }
            if found.is_some() || !byte.is_power_of_two() {
                return None;
            }
            found = Some((31 - i as u32) * 8 + byte.trailing_zeros());
        }
        found
    }
}

impl Default for MaxTarget {
    /// 2^244 (`DEFAULT_LOG2`): byte[1] = 0x10.
    fn default() -> Self {
        Self::pow2(Self::DEFAULT_LOG2).expect("DEFAULT_LOG2 is within 1..=255")
    }
}

impl std::fmt::Display for MaxTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.log2_exact() {
            Some(n) => write!(f, "2^{n}"),
            None => write!(f, "0x{}", hex::encode(self.0)),
        }
    }
}

/// log2 of the expected hashes per share, `2^256 / target`. Independent of
/// any network's max_target, so it stays correct even if `MAX_TARGET` is
/// mis-set.
pub fn share_work_log2(target: &[u8; 32]) -> f64 {
    let t = target.iter().fold(0f64, |acc, &b| acc * 256.0 + b as f64);
    if t <= 0.0 {
        return 256.0;
    }
    256.0 - t.log2()
}

/// One-line description of a share target for the worker's logs: the
/// difficulty against the configured network ceiling, the raw target, the
/// network-independent work per share, and the ceiling actually used.
pub fn describe_share_target(target: &[u8; 32], max_target: &MaxTarget) -> String {
    format!(
        "share_difficulty={} share_target={} share_work=2^{:.2} hashes \
         (vs max_target={}; distinct from header_bits)",
        difficulty_vs_max_target(target, max_target.as_bytes()),
        hex::encode(target),
        share_work_log2(target),
        max_target,
    )
}

#[cfg(test)]
mod tests {
    use super::{describe_share_target, difficulty_vs_max_target, share_work_log2, Job, MaxTarget};

    fn sample_snph(job_id: u32, prev_byte: u8) -> Vec<u8> {
        let mut data = vec![0u8; 52];
        data[4..8].copy_from_slice(&job_id.to_le_bytes());
        data[8] = prev_byte;
        data[40..44].copy_from_slice(&1_700_000_000u32.to_le_bytes());
        data[44..48].copy_from_slice(&0x1e0fffffu32.to_le_bytes());
        data[48..52].copy_from_slice(&42i32.to_le_bytes());
        data
    }

    /// Build a CB-4-shaped `NewMiningJob` payload by hand (mirrors
    /// `messages.rs::NewMiningJob::encode`'s field order exactly).
    fn sample_nmj(job_id: u32, version: u32, aux_byte: u8) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(&0u32.to_le_bytes()); // channel_id
        data.extend_from_slice(&job_id.to_le_bytes());
        data.push(0); // future_job = false
        data.extend_from_slice(&version.to_le_bytes());
        data.push(1); // version_rolling_allowed
        data.push(0); // coinbase_prefix len = 0
        data.push(0); // coinbase_suffix len = 0
        data.extend_from_slice(&[aux_byte; 32]); // aux_hash
        data.push(0); // clean_jobs = false
        data
    }

    #[test]
    fn snph_before_nmj_updates_prev_without_changing_job_id() {
        let prefix = [0u8; 4];
        let mut job = Job::from_new_mining_job(&sample_nmj(1, 1, 0xAA), &prefix).unwrap();
        job.set_prev_hash_from_msg(&sample_snph(2, 0xBB));
        assert_eq!(job.job_id, 1, "SNPH must not advance wire job_id before NMJ");
        assert_eq!(job.prev_hash[0], 0xBB);
        assert!(job.has_prev_hash());
    }

    #[test]
    fn take_if_newly_ready_fires_once_per_job_id() {
        let prefix = [0u8; 4];
        let mut job = Job::from_new_mining_job(&sample_nmj(1, 1, 0xAA), &prefix).unwrap();
        // Not ready yet (no matching SetNewPrevHash) — must not fire.
        assert!(!job.take_if_newly_ready());

        job.set_prev_hash_from_msg(&sample_snph(1, 0x11));
        // First time this job_id becomes ready — must fire exactly once.
        assert!(job.take_if_newly_ready());

        // Heartbeat re-broadcast of the *same* job_id: merging identical
        // data must not re-fire, even though is_ready() stays true. This is
        // the exact case that trapped the E3 worker mining nonce 0 forever
        // — every re-broadcast wrongly signaled "new job, reset search."
        job.merge_new_mining_job(&sample_nmj(1, 1, 0xAA), &prefix).unwrap();
        assert!(job.is_ready());
        assert!(!job.take_if_newly_ready());
        job.set_prev_hash_from_msg(&sample_snph(1, 0x11));
        assert!(!job.take_if_newly_ready());

        // A genuinely new job_id must fire again.
        job.merge_new_mining_job(&sample_nmj(2, 2, 0xCC), &prefix).unwrap();
        assert!(!job.take_if_newly_ready(), "job_id=2 has no matching prev_hash yet");
        job.set_prev_hash_from_msg(&sample_snph(2, 0x22));
        assert!(job.take_if_newly_ready());
        assert!(!job.take_if_newly_ready(), "must not double-fire for job_id=2 either");
    }

    #[test]
    fn full_job_refresh_sequence_matches_pool_header_fields() {
        let prefix = [0u8; 4];
        let mut job = Job::from_new_mining_job(&sample_nmj(1, 1, 0xAA), &prefix).unwrap();
        job.set_prev_hash_from_msg(&sample_snph(1, 0x11));
        job.merge_new_mining_job(&sample_nmj(2, 2, 0xCC), &prefix).unwrap();
        job.set_prev_hash_from_msg(&sample_snph(2, 0x22));
        job.merge_new_mining_job(&sample_nmj(2, 2, 0xDD), &prefix).unwrap();

        assert_eq!(job.job_id, 2);
        assert_eq!(job.version, 2);
        assert_eq!(job.prev_hash[0], 0x22);
        assert_eq!(job.aux_hash[0], 0xDD);

        let hdr = job.build_header(0x1234_5678);
        assert_eq!(&hdr[0..4], &2u32.to_le_bytes());
        assert_eq!(hdr[4], 0x22);
        assert_eq!(&hdr[76..80], &0x1234_5678u32.to_le_bytes());
    }

    #[test]
    fn coinbase_prefix_and_suffix_round_trip() {
        let prefix = [0u8; 4];
        let mut data = Vec::new();
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&7u32.to_le_bytes());
        data.push(0);
        data.extend_from_slice(&1u32.to_le_bytes());
        data.push(1);
        data.push(3);
        data.extend_from_slice(&[0x01, 0x02, 0x03]);
        data.push(2);
        data.extend_from_slice(&[0x04, 0x05]);
        data.extend_from_slice(&[0xEE; 32]);
        data.push(1); // clean_jobs = true

        let job = Job::from_new_mining_job(&data, &prefix).unwrap();
        assert_eq!(job.coinbase_prefix, vec![0x01, 0x02, 0x03]);
        assert_eq!(job.coinbase_suffix, vec![0x04, 0x05]);
        assert_eq!(job.aux_hash, [0xEE; 32]);
        assert!(job.clean_jobs);
    }

    #[test]
    fn different_extranonce2_changes_commitment_hash() {
        let prefix = [1, 2, 3, 4];
        let mut job = Job::from_new_mining_job(&sample_nmj(1, 1, 0xAA), &prefix).unwrap();
        job.extranonce2 = 0;
        let h1 = job.commitment_hash();
        job.extranonce2 = 1;
        let h2 = job.commitment_hash();
        assert_ne!(h1, h2);
    }

    #[test]
    fn different_extranonce_prefix_changes_commitment_hash() {
        let mut job_a = Job::from_new_mining_job(&sample_nmj(1, 1, 0xAA), &[1, 0, 0, 0]).unwrap();
        let job_b = Job::from_new_mining_job(&sample_nmj(1, 1, 0xAA), &[2, 0, 0, 0]).unwrap();
        job_a.extranonce_prefix = [1, 0, 0, 0];
        assert_ne!(job_a.commitment_hash(), job_b.commitment_hash());
    }

    #[test]
    fn share_difficulty_vs_2_240_known_values() {
        // Regression for the old hardcoded ceiling, now an explicit argument.
        let m240 = MaxTarget::pow2(240).unwrap();
        assert_eq!(difficulty_vs_max_target(m240.as_bytes(), m240.as_bytes()), 1);
        // 2^234 = 2^240 / 64
        let mut t64 = [0u8; 32];
        t64[2] = 0x04;
        assert_eq!(difficulty_vs_max_target(&t64, m240.as_bytes()), 64);
        // Soft all-ones target → difficulty 1
        assert_eq!(difficulty_vs_max_target(&[0xff; 32], m240.as_bytes()), 1);
    }

    // ── Network max_target (R2a, Nov 18 2026) ────────────────────────────
    // The pool builds share targets as `max_target / D` from the chain's
    // genesis `beacon.max_target` (Fast 2^252, heavy 2^248, devnet/testnets
    // 2^244). The worker must divide by the same ceiling to report D.

    /// Exact big-endian `num / d` (long division), mirroring the pool's
    /// `divide_u256_by_u64` used by `difficulty_to_nbits_with_max_target`.
    fn div_u256_be(num: &[u8; 32], d: u64) -> [u8; 32] {
        let mut out = [0u8; 32];
        let mut rem: u128 = 0;
        for i in 0..32 {
            let cur = (rem << 8) | num[i] as u128;
            out[i] = (cur / d as u128) as u8;
            rem = cur % d as u128;
        }
        out
    }

    #[test]
    fn max_target_pow2_bytes_match_network_ceilings() {
        let mut m240 = [0u8; 32];
        m240[1] = 0x01;
        let mut m244 = [0u8; 32];
        m244[1] = 0x10; // GENESIS_MAX_TARGET_CPU / devnet
        let mut m248 = [0u8; 32];
        m248[0] = 0x01;
        let mut m252 = [0u8; 32];
        m252[0] = 0x10;
        assert_eq!(MaxTarget::pow2(240).unwrap().as_bytes(), &m240);
        assert_eq!(MaxTarget::pow2(244).unwrap().as_bytes(), &m244);
        assert_eq!(MaxTarget::pow2(248).unwrap().as_bytes(), &m248);
        assert_eq!(MaxTarget::pow2(252).unwrap().as_bytes(), &m252);
        assert_eq!(MaxTarget::default(), MaxTarget::pow2(MaxTarget::DEFAULT_LOG2).unwrap());
        assert_eq!(MaxTarget::DEFAULT_LOG2, 244);
    }

    #[test]
    fn max_target_parse_and_display() {
        let m252 = MaxTarget::pow2(252).unwrap();
        assert_eq!(MaxTarget::parse("252").unwrap(), m252);
        assert_eq!(MaxTarget::parse("2^252").unwrap(), m252);
        assert_eq!(MaxTarget::parse(" 2^252 ").unwrap(), m252);
        assert_eq!(
            MaxTarget::parse("0010000000000000000000000000000000000000000000000000000000000000").unwrap(),
            MaxTarget::pow2(244).unwrap()
        );
        assert_eq!(
            MaxTarget::parse("0x0100000000000000000000000000000000000000000000000000000000000000").unwrap(),
            MaxTarget::pow2(248).unwrap()
        );
        assert!(MaxTarget::parse("0").is_err());
        assert!(MaxTarget::parse("256").is_err());
        assert!(MaxTarget::parse("abc").is_err());
        assert!(MaxTarget::parse(&"0".repeat(64)).is_err());
        assert_eq!(m252.to_string(), "2^252");
        assert_eq!(m252.log2_exact(), Some(252));
        let mut odd = [0u8; 32];
        odd[1] = 0x30;
        let odd = MaxTarget::parse(&hex::encode(odd)).unwrap();
        assert_eq!(odd.log2_exact(), None);
        assert!(odd.to_string().starts_with("0x0030"));
    }

    #[test]
    fn share_difficulty_divides_by_network_max_target_fast_2_252() {
        let max = MaxTarget::pow2(252).unwrap();
        for d in [1u64, 64, 1015, 4062, 16_250, 65_000, 250_000] {
            let target = div_u256_be(max.as_bytes(), d);
            assert_eq!(
                difficulty_vs_max_target(&target, max.as_bytes()),
                d,
                "target = 2^252 / {d} must read back as D={d}"
            );
        }
    }

    #[test]
    fn share_difficulty_divides_by_network_max_target_heavy_and_devnet() {
        let m248 = MaxTarget::pow2(248).unwrap();
        let m244 = MaxTarget::pow2(244).unwrap();
        for d in [128u64, 1015, 65_000] {
            assert_eq!(difficulty_vs_max_target(&div_u256_be(m248.as_bytes(), d), m248.as_bytes()), d);
            assert_eq!(difficulty_vs_max_target(&div_u256_be(m244.as_bytes(), d), m244.as_bytes()), d);
        }
    }

    /// The live share target Kameniar sent in R2a (Fast, genesis D 65,000,
    /// asserted_s = 2 → 65,000 / 4), copied from A.log's low-difficulty lines.
    #[test]
    fn r2a_observed_pool_target_reads_as_d_16250_on_fast() {
        let v = hex::decode("000040871ae04591a8f9cb010a2d4edd1ef8d906656449fae5501fc27f3a623c").unwrap();
        let mut t = [0u8; 32];
        t.copy_from_slice(&v);
        assert_eq!(difficulty_vs_max_target(&t, MaxTarget::pow2(252).unwrap().as_bytes()), 16_250);
        assert_eq!(difficulty_vs_max_target(&t, MaxTarget::pow2(244).unwrap().as_bytes()), 63);
        assert!((share_work_log2(&t) - 17.988).abs() < 0.01);
    }

    #[test]
    fn describe_share_target_shows_actual_max_target() {
        let max = MaxTarget::pow2(252).unwrap();
        let target = div_u256_be(max.as_bytes(), 1015);
        let line = describe_share_target(&target, &max);
        assert!(line.contains("max_target=2^252"), "{line}");
        assert!(!line.contains("2^240"), "{line}");
        assert!(line.contains("share_difficulty=1015 "), "{line}");
        assert!(line.contains(&format!("share_target={}", hex::encode(target))), "{line}");
    }

    #[test]
    fn job_share_difficulty_uses_given_max_target() {
        let max = MaxTarget::pow2(252).unwrap();
        let mut job = Job::default();
        job.target = div_u256_be(max.as_bytes(), 1015);
        assert_eq!(job.share_difficulty(&max), 1015);
        assert_eq!(job.share_difficulty(&MaxTarget::pow2(244).unwrap()), 3);
    }

    #[test]
    fn share_work_log2_is_network_independent() {
        assert!((share_work_log2(MaxTarget::pow2(252).unwrap().as_bytes()) - 4.0).abs() < 1e-9);
        assert!((share_work_log2(MaxTarget::pow2(244).unwrap().as_bytes()) - 12.0).abs() < 1e-9);
        assert_eq!(share_work_log2(&[0u8; 32]), 256.0);
    }
}
