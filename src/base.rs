// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Self-contained primitives with no internal dependencies: byte offsets and ranges ([`byte`]),
//! text and path escaping ([`escape`]), byte hashing ([`hash`]), reusable object pooling
//! ([`pool`]), and a lazily built thread pool with ordered, fallible batch execution ([`worker`]).

pub mod byte;
pub mod escape;
pub mod hash;
pub mod pool;
pub mod worker;
