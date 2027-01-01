// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One library call, with its input built before timing and its output checked afterwards.

use std::fmt;
use std::hint::black_box;
use std::path::Path;
use std::time::{Duration, Instant};

use fingerpost::{EditOptions, FindOptions, Fingerpost, ReadOptions, RenderOptions};

use crate::harness;

pub enum Operation<'a> {
    Read(ReadOptions<'a>),
    Find(FindOptions<'a>),
    Edit(EditOptions<'a>),
}

impl Operation<'_> {
    /// Reopen even in a reused session so open cost stays included.
    pub fn measure(
        &self,
        path: &Path,
        session: Session<'_>,
        render: RenderOptions,
        expected: Expected<'_>,
    ) -> Duration {
        let start = Instant::now();
        let output = match session {
            Session::Fresh(threads) => {
                let fingerpost = Fingerpost::new().threads(Some(threads));
                self.run(&fingerpost, path, render)
            }
            Session::Reused(fingerpost) => self.run(fingerpost, path, render),
        };
        black_box(&output);
        let elapsed = start.elapsed();
        output.verify(expected);
        elapsed
    }

    fn run(&self, fingerpost: &Fingerpost, path: &Path, render: RenderOptions) -> Response {
        let document = harness::open(fingerpost, path);
        match self {
            Self::Read(options) => document.read(options, render).map(|result| {
                Response::write(result.has_failures(), result.output_len(), |text| {
                    result.write_into(text)
                })
            }),
            Self::Find(options) => document.find(options, render).map(|result| {
                Response::write(result.has_failures(), result.output_len(), |text| {
                    result.write_into(text)
                })
            }),
            Self::Edit(options) => document.edit(options, render).map(|result| {
                Response::write(result.has_failures(), result.output_len(), |text| {
                    result.write_into(text)
                })
            }),
        }
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    }
}

#[derive(Clone, Copy)]
pub enum Session<'a> {
    Fresh(usize),
    Reused(&'a Fingerpost),
}

#[derive(Clone, Copy)]
pub enum Expected<'a> {
    Success(&'a str),
    Failure(&'a str),
}

struct Response {
    failed: bool,
    planned: usize,
    text: String,
}

impl Response {
    fn write(failed: bool, planned: usize, write: impl FnOnce(&mut String) -> fmt::Result) -> Self {
        let mut text = String::with_capacity(planned);
        write(&mut text).unwrap_or_else(|error| panic!("render: {error}"));
        Self {
            failed,
            planned,
            text,
        }
    }

    fn verify(&self, expected: Expected<'_>) {
        assert_eq!(self.planned, self.text.len(), "incorrect output_len()");
        assert_eq!(self.failed, matches!(expected, Expected::Failure(_)));
        let (Expected::Success(text) | Expected::Failure(text)) = expected;
        if self.text != text {
            let offset = self
                .text
                .bytes()
                .zip(text.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            panic!(
                "output differs at byte {offset}: got {} bytes, expected {}",
                self.text.len(),
                text.len()
            );
        }
    }
}
