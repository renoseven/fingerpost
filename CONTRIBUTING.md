[简体中文](docs/zh-CN/CONTRIBUTING.md)

# Contributing to fingerpost

Before submitting a patch, follow the [build and test instructions in the README](README.md#building-and-testing).

## Commit messages

Keep each commit focused on one logical change. Except for the repository’s initial commit (`Initial commit`), start each commit message with a line in this format:

```text
<type>(<scope>): <subject>
```

Limit the first line to 72 characters, including the prefix.

- `type`: Choose `feat`, `fix`, `docs`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, `style`, or `revert`.
- `scope`: Choose a scope from the table below, or omit it along with the parentheses.
- `subject`: Describe the change in English. Use the imperative mood, start with a lowercase letter, and omit the final period.

| Scope | Use for |
|---|---|
| `core` | The `fingerpost` library (modules under `src/` except `src/bin/`) |
| `cli` | Changes limited to the command-line program |
| `mcp` | Changes limited to the MCP server |
| `integration` | Integration tests and shared fixtures under `tests/` |
| `bench` | Performance benchmarks under `benches/` |
| `design` | Design, the fingerprint algorithm, the specification, or [architecture and implementation](docs/en-US/architecture.md) |
| `readme` | The README |
| `research` | [Experiments and evaluation](docs/en-US/research.md) |

For unit tests, use the scope of the module under test: `core`, `cli`, or `mcp`.

Examples:

```text
feat(core): match headings by whole words
test(integration): compare CLI and MCP output
test(bench): measure section lookup latency
docs(design): record the build targets
docs(readme): show the install command
```

The body is optional. If you include one, separate it from the first line with a blank line and wrap it at 72 columns. Use `-` for list items.

For a breaking change, add `!` after the type or `(scope)` and describe the impact in a `BREAKING CHANGE:` footer.

## Sign-off

End every commit message with a `Signed-off-by` trailer to certify that your contribution meets the [Developer Certificate of Origin (DCO)](https://developercertificate.org/). Use `git commit -s` to add the trailer automatically. GPG signing is optional.

## File headers

Start every new `.rs` file, including `build.rs` and test files, with the following header. Fill in the year of creation, your own name, and your email address:

```text
// SPDX-FileCopyrightText: YYYY Your Name <you@example.com>
// SPDX-License-Identifier: MIT OR Apache-2.0
```

Keep existing copyright notices when editing a file. To add your own, insert a separate `SPDX-FileCopyrightText` line before the license identifier.

## Documentation

If your change affects how fingerpost behaves, update the relevant documentation in the same patch. The [documentation index](README.md#documentation) describes what each document covers.

## License

Contributions are dual-licensed under the same terms as fingerpost: [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
