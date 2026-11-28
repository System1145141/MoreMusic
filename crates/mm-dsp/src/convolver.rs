//! FFT convolution helpers.
//!
//! Two shapes are needed by the plugin port:
//!
//! * [OverlapSaveConvolver] for the 4096-tap linear-phase EQ. Overlap-save with
//!   the current block included evaluates the exact FIR for the samples being
//!   produced, so the only delay is the kernel's own group delay (2048).
//! * [PartitionedConvolver] for the 2 s synthetic reverb impulse (up to 96000
//!   taps), using uniform partitions and an FFT delay line.

#![allow(clippy::needless_range_loop)]
use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

/// Exact overlap-save convolution with a fixed FFT size.
pub struct OverlapSaveConvolver {
    nfft: usize,
    mask: usize,
    kernel_len: usize,
    max_chunk: usize,
    kernel_spec: Vec<Complex32>,
    state: Vec<f32>,
    head: usize,
    time: Vec<Complex32>,
    scratch: Vec<Complex32>,
    fft: Arc<dyn Fft<f32>>,
    ifft: Arc<dyn Fft<f32>>,
}

impl OverlapSaveConvolver {
    /// Build a convolver for the kernel. nfft must be at least
    /// kernel.len() + max_chunk - 1 for the blocks you intend to process;
    /// use 8192 with a 4096-tap kernel to accept blocks up to 4097.
    pub fn new(kernel: &[f32], nfft: usize) -> Self {
        let nfft = nfft.max(64).next_power_of_two();
        let mut planner = FftPlanner::new();
        let fft = planner.plan_fft_forward(nfft);
        let ifft = planner.plan_fft_inverse(nfft);
        let scratch_len = fft
            .get_inplace_scratch_len()
            .max(ifft.get_inplace_scratch_len());
        let mut scratch = vec![Complex32::new(0.0, 0.0); scratch_len];
        let mut kernel_spec = vec![Complex32::new(0.0, 0.0); nfft];
        for (slot, k) in kernel_spec.iter_mut().zip(kernel.iter()) {
            *slot = Complex32::new(*k, 0.0);
        }
        fft.process_with_scratch(&mut kernel_spec, &mut scratch);
        let kernel_len = kernel.len().max(1);
        let max_chunk = nfft.saturating_sub(kernel_len) + 1;
        Self {
            nfft,
            mask: nfft - 1,
            kernel_len,
            max_chunk,
            kernel_spec,
            state: vec![0.0; nfft],
            head: 0,
            time: vec![Complex32::new(0.0, 0.0); nfft],
            scratch,
            fft,
            ifft,
        }
    }

    /// Number of taps in the kernel.
    pub fn kernel_len(&self) -> usize {
        self.kernel_len
    }

    /// Largest block accepted by a single process call.
    pub fn max_chunk(&self) -> usize {
        self.max_chunk
    }

    /// FFT size.
    pub fn nfft(&self) -> usize {
        self.nfft
    }

    /// Convolve input into output (same length, at most max_chunk).
    pub fn process(&mut self, input: &[f32], output: &mut [f32]) {
        let c = input.len().min(output.len()).min(self.max_chunk);
        if c == 0 {
            return;
        }
        for &v in input.iter().take(c) {
            self.state[self.head] = if v.is_finite() { v } else { 0.0 };
            self.head = (self.head + 1) & self.mask;
        }
        for (i, slot) in self.time.iter_mut().enumerate() {
            *slot = Complex32::new(self.state[(self.head + i) & self.mask], 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.time, &mut self.scratch);
        for (slot, k) in self.time.iter_mut().zip(self.kernel_spec.iter()) {
            *slot *= *k;
        }
        self.ifft
            .process_with_scratch(&mut self.time, &mut self.scratch);
        let scale = 1.0 / self.nfft as f32;
        for (j, slot) in output.iter_mut().take(c).enumerate() {
            *slot = self.time[self.nfft - c + j].re * scale;
        }
    }

    /// Clear the delay line.
    pub fn reset(&mut self) {
        self.state = vec![0.0; self.nfft];
        self.head = 0;
    }
}

/// Uniform-partitioned convolution for long impulses (reverb).
pub struct PartitionedConvolver {
    block: usize,
    nfft: usize,
    partitions: usize,
    kernel: Vec<Vec<Complex32>>,
    fdl: Vec<Vec<Complex32>>,
    pos: usize,
    prev: Vec<f32>,
    time: Vec<Complex32>,
    acc: Vec<Complex32>,
    scratch: Vec<Complex32>,
    fft: Arc<dyn Fft<f32>>,
    ifft: Arc<dyn Fft<f32>>,
}

impl PartitionedConvolver {
    /// Build a partitioned convolver for kernel with the given block size.
    pub fn new(kernel: &[f32], block: usize) -> Self {
        let block = block.max(16).next_power_of_two();
        let nfft = block * 2;
        let partitions = kernel.len().div_ceil(block).max(1);
        let mut planner = FftPlanner::new();
        let fft = planner.plan_fft_forward(nfft);
        let ifft = planner.plan_fft_inverse(nfft);
        let scratch_len = fft
            .get_inplace_scratch_len()
            .max(ifft.get_inplace_scratch_len());
        let mut scratch = vec![Complex32::new(0.0, 0.0); scratch_len];
        let mut kernel_specs = Vec::with_capacity(partitions);
        let mut buf = vec![Complex32::new(0.0, 0.0); nfft];
        for p in 0..partitions {
            for slot in buf.iter_mut() {
                *slot = Complex32::new(0.0, 0.0);
            }
            let start = p * block;
            let end = (start + block).min(kernel.len());
            for i in start..end {
                buf[i - start] = Complex32::new(kernel[i], 0.0);
            }
            fft.process_with_scratch(&mut buf, &mut scratch);
            kernel_specs.push(buf.clone());
        }
        Self {
            block,
            nfft,
            partitions,
            kernel: kernel_specs,
            fdl: vec![vec![Complex32::new(0.0, 0.0); nfft]; partitions],
            pos: 0,
            prev: vec![0.0; block],
            time: vec![Complex32::new(0.0, 0.0); nfft],
            acc: vec![Complex32::new(0.0, 0.0); nfft],
            scratch,
            fft,
            ifft,
        }
    }

    /// Partition block size in samples.
    pub fn block(&self) -> usize {
        self.block
    }

    /// Number of partitions (kernel length rounded up to blocks).
    pub fn partitions(&self) -> usize {
        self.partitions
    }

    /// Process exactly one block: input and output must be block long.
    pub fn process(&mut self, input: &[f32], output: &mut [f32]) {
        let b = self.block;
        for i in 0..b {
            self.time[i] = Complex32::new(self.prev[i], 0.0);
            self.time[b + i] = Complex32::new(input[i], 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.time, &mut self.scratch);
        self.fdl[self.pos].copy_from_slice(&self.time);
        for slot in self.acc.iter_mut() {
            *slot = Complex32::new(0.0, 0.0);
        }
        // Both spectra are Hermitian (real input, real kernel), so only the
        // non-negative half needs the complex MAC; mirror it afterwards. This
        // is mathematically identical to the full-spectrum product but halves
        // the dominant inner loop.
        let half = self.nfft / 2;
        for p in 0..self.partitions {
            let idx = (self.pos + self.partitions - p) % self.partitions;
            let src = &self.fdl[idx];
            let h = &self.kernel[p];
            for i in 0..=half {
                let a = self.acc[i];
                let x = src[i];
                let k = h[i];
                self.acc[i] = Complex32::new(
                    a.re + x.re * k.re - x.im * k.im,
                    a.im + x.re * k.im + x.im * k.re,
                );
            }
        }
        for i in (half + 1)..self.nfft {
            self.acc[i] = self.acc[self.nfft - i].conj();
        }
        self.acc[0].im = 0.0;
        self.acc[half].im = 0.0;
        self.ifft
            .process_with_scratch(&mut self.acc, &mut self.scratch);
        let scale = 1.0 / self.nfft as f32;
        // Uniformly partitioned overlap-save: the second half of each
        // accumulate block is the valid output for the current input block,
        // because H_p carries only B taps inside a 2B transform.
        for j in 0..b {
            let v = self.acc[b + j].re * scale;
            output[j] = if v.is_finite() { v } else { 0.0 };
        }
        self.prev.copy_from_slice(&input[..b]);
        self.pos = (self.pos + 1) % self.partitions;
    }

    /// Clear the delay line and overlap.
    pub fn reset(&mut self) {
        for row in self.fdl.iter_mut() {
            for slot in row.iter_mut() {
                *slot = Complex32::new(0.0, 0.0);
            }
        }
        self.prev = vec![0.0; self.block];
        self.pos = 0;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;

    fn lcg(n: usize) -> Vec<f32> {
        let mut s = 0x1234_5678u32;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (s >> 8) as f32 / 8_388_608.0 - 1.0
            })
            .collect()
    }

    fn direct(kernel: &[f32], input: &[f32]) -> Vec<f32> {
        let mut out = vec![0.0_f32; input.len()];
        for (n, slot) in out.iter_mut().enumerate() {
            let mut acc = 0.0_f32;
            for (k, h) in kernel.iter().enumerate() {
                if n >= k {
                    acc += h * input[n - k];
                }
            }
            *slot = acc;
        }
        out
    }

    #[test]
    fn overlap_save_matches_direct_convolution() {
        let kernel = lcg(129);
        let input = lcg(600);
        let mut conv = OverlapSaveConvolver::new(&kernel, 256);
        assert_eq!(conv.max_chunk(), 128);
        let mut out = vec![0.0_f32; input.len()];
        for (chunk_in, chunk_out) in input
            .chunks(conv.max_chunk())
            .zip(out.chunks_mut(conv.max_chunk()))
        {
            conv.process(chunk_in, chunk_out);
        }
        let want = direct(&kernel, &input);
        for (i, (a, b)) in out.iter().zip(want.iter()).enumerate() {
            assert!((a - b).abs() < 2e-4, "sample {i}: {a} vs {b}");
        }
    }

    #[test]
    fn overlap_save_is_exact_for_a_delta_kernel() {
        let kernel = [0.0_f32, 0.0, 1.0, 0.0];
        let mut conv = OverlapSaveConvolver::new(&kernel, 64);
        let mut out = vec![0.0_f32; 8];
        let input = [0.0_f32, 0.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0];
        conv.process(&input, &mut out);
        for (i, v) in out.iter().enumerate() {
            // kernel index 2 delays the source by two frames: 0.5 at index 4
            let want = if i == 4 { 0.5 } else { 0.0 };
            assert!((v - want).abs() < 1e-6, "sample {i} = {v}");
        }
    }

    #[test]
    fn partitioned_matches_direct_convolution() {
        let kernel = lcg(300);
        let input = lcg(640);
        let mut conv = PartitionedConvolver::new(&kernel, 64);
        assert_eq!(conv.block(), 64);
        assert_eq!(conv.partitions(), 5);
        let mut out = vec![0.0_f32; input.len()];
        let mut block = [0.0_f32; 64];
        for (m, chunk) in input.as_chunks::<64>().0.iter().enumerate() {
            conv.process(chunk, &mut block);
            out[m * 64..m * 64 + 64].copy_from_slice(&block);
        }
        let want = direct(&kernel, &input);
        for (i, (a, b)) in out.iter().zip(want.iter()).enumerate() {
            assert!((a - b).abs() < 1e-4, "sample {i}: {a} vs {b}");
        }
    }

    #[test]
    fn partitioned_reset_clears_tail() {
        let kernel = [0.5_f32, 0.25];
        let mut conv = PartitionedConvolver::new(&kernel, 16);
        let mut out = [0.0_f32; 16];
        conv.process(&[1.0; 16], &mut out);
        conv.reset();
        conv.process(&[0.0; 16], &mut out);
        assert!(out.iter().all(|v| v.abs() < 1e-9));
    }
}
