//! A converter that has grown too large ends between two papers, and its
//! supervisor starts it afresh.
//!
//! On Apple chips with SME, ONNX Runtime's convolution (Arm KleidiAI) keeps a
//! table for every input it has not seen before, for as long as the process
//! lives: some 14 MB for each page of a paper, 52 GB in four and a half days
//! (<https://github.com/microsoft/onnxruntime/issues/28231>). `ort`
//! 2.0.0-rc.11 links 1.23.2, which has no switch for it. 1.31.0 has one, but
//! needed 4 GB before the first page and 10 GB during it, with that switch
//! off too (measured 2026-12-23), so an upgrade is not the way out yet.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crate::server::ServerState;

const RENEW_ABOVE_BYTES: u64 = 4 << 30;
const LOOK_EVERY: Duration = Duration::from_secs(30);

/// Ends the process once it holds more than [`RENEW_ABOVE_BYTES`]. Every place
/// is taken first: the papers in hand are finished, and a new one is told
/// "at capacity; retry later" as on any busy converter. One that has converted
/// nothing yet stays: starting it again would not make it smaller.
pub async fn end_when_grown(state: Arc<ServerState>) {
    let places = u32::try_from(state.config.vlm_concurrency).unwrap_or(u32::MAX);
    loop {
        tokio::time::sleep(LOOK_EVERY).await;
        let conversions = state.total_conversions.load(Ordering::Relaxed);
        let held = match held_bytes() {
            Ok(held) if held > RENEW_ABOVE_BYTES && conversions > 0 => held,
            Ok(_) => continue,
            Err(e) => {
                tracing::error!("this converter cannot read how much memory it holds: {e}");
                return;
            }
        };
        tracing::info!(
            held_mb = held >> 20,
            conversions,
            "grown too large: ends after the papers in hand, and starts afresh"
        );
        if state.admission.acquire_many(places).await.is_ok() {
            std::process::exit(0);
        }
    }
}

/// What macOS counts against this process, swapped-out pages included.
fn held_bytes() -> std::io::Result<u64> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: `usage` is a writable rusage_info_v4, the flavor asked for.
    let status = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V4,
            usage.as_mut_ptr().cast(),
        )
    };
    if status != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the call succeeded and filled it in.
    Ok(unsafe { usage.assume_init() }.ri_phys_footprint)
}

#[cfg(test)]
mod tests {
    const TAKEN_BYTES: usize = 256 << 20;

    #[test]
    fn memory_that_is_in_use_is_counted() {
        let mut taken = vec![0_u8; TAKEN_BYTES];
        for page in taken.chunks_mut(4096) {
            page[0] = 1;
        }
        let held = super::held_bytes().expect("read");
        assert!(held >= TAKEN_BYTES as u64, "{held} bytes held");
        std::hint::black_box(&taken);
    }
}
