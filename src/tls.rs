// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The cryptography that TLS runs on, which depends on the architecture.

use rustls::crypto::CryptoProvider;
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
use rustls::crypto::aws_lc_rs;

/// `graviola` on `x86_64` and `aarch64`.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[must_use]
pub fn provider() -> CryptoProvider {
    rustls_graviola::default_provider()
}

/// AWS-LC on the other architectures.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
#[must_use]
pub fn provider() -> CryptoProvider {
    aws_lc_rs::default_provider()
}
