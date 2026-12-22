//! Raw LZ4 block decompressor for SquashFS lz4 blocks.

use alloc::vec::Vec;

use kernel_core::{KernelError, KernelResult};

/// Decompress one raw LZ4 block with a bounded output size.
pub(crate) fn decompress_lz4(input: &[u8], max_out: usize) -> KernelResult<Vec<u8>> {
    let mut output = Vec::new();
    let mut reserve = max_out.min(64 * 1024);
    output
        .try_reserve_exact(reserve)
        .map_err(|_| KernelError::NoMemory)?;
    let mut push = |output: &mut Vec<u8>, byte: u8| -> KernelResult<()> {
        if output.len() >= max_out {
            return Err(KernelError::Corrupted);
        }
        if output.len() == output.capacity() {
            reserve = reserve.saturating_mul(2).max(64).min(max_out);
            let extra = reserve.saturating_sub(output.len());
            output
                .try_reserve(extra)
                .map_err(|_| KernelError::NoMemory)?;
        }
        output.push(byte);
        Ok(())
    };
    let mut pos = 0usize;
    while pos < input.len() {
        let token = input[pos];
        pos += 1;
        let mut literal_len = usize::from(token >> 4);
        if literal_len == 15 {
            loop {
                let byte = *input.get(pos).ok_or(KernelError::Corrupted)?;
                pos += 1;
                literal_len = literal_len
                    .checked_add(usize::from(byte))
                    .ok_or(KernelError::Corrupted)?;
                if byte != 255 {
                    break;
                }
            }
        }
        if pos + literal_len > input.len() {
            return Err(KernelError::Corrupted);
        }
        for &byte in &input[pos..pos + literal_len] {
            push(&mut output, byte)?;
        }
        pos += literal_len;
        if pos == input.len() {
            // The last sequence may contain only literals.
            break;
        }
        if pos + 2 > input.len() {
            return Err(KernelError::Corrupted);
        }
        let offset = usize::from(input[pos]) | (usize::from(input[pos + 1]) << 8);
        pos += 2;
        if offset == 0 || offset > output.len() {
            return Err(KernelError::Corrupted);
        }
        let mut match_len = usize::from(token & 0x0f);
        if match_len == 15 {
            loop {
                let byte = *input.get(pos).ok_or(KernelError::Corrupted)?;
                pos += 1;
                match_len = match_len
                    .checked_add(usize::from(byte))
                    .ok_or(KernelError::Corrupted)?;
                if byte != 255 {
                    break;
                }
            }
        }
        match_len += 4;
        for _ in 0..match_len {
            let byte = output[output.len() - offset];
            push(&mut output, byte)?;
        }
    }
    Ok(output)
}
