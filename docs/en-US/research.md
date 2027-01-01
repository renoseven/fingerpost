[简体中文](../zh-CN/research.md)

# fingerpost Experiments and Evaluation

On document tasks in Cursor, enabling fingerpost reduced both tool rounds and total tokens required to complete the same set of tasks. This document reports client comparison results and several design experiments; it does not extrapolate full development-session costs from these findings.

## 1 Client Comparison

On January 1, 2027, three configurations were compared in the Cursor agent CLI. The baseline group used only the client's built-in tools. The CLI group added the `fingerpost` command and `AGENTS.md` instructions, and the MCP group connected the `fingerpost-mcp` server.

The table below lists reductions relative to the baseline group, with 95% intervals in parentheses.

| Integration | Tool round reduction | Total token reduction |
|---|---:|---:|
| CLI + `AGENTS.md` | 18.6% (12.0%–24.5%) | 12.7% (6.0%–18.5%) |
| MCP | 17.0% (11.7%–22.1%) | 11.9% (5.2%–17.6%) |

Each of the three groups had 372 user turns, and all file checks passed. Answers from both the CLI and MCP groups also contained the key information required by the tasks.

### 1.1 Models and Tasks

Six models each completed the same 12 multilingual document tasks under all three configurations. Each row uses that model's usage with built-in client tools alone as the baseline (`−` indicates a reduction, `+` an increase).

| Cursor Model ID | CLI tool rounds | CLI Total Tokens | MCP tool rounds | MCP Total Tokens |
|---|---:|---:|---:|---:|
| `claude-opus-5-5-medium` | −13.8% | −7.1% | −3.8% | +4.9% |
| `gpt-6.2-sol-medium` | −35.2% | −21.0% | −26.7% | −16.9% |
| `gemini-4-neon-medium` | −21.3% | −6.3% | −15.7% | −7.3% |
| `grok-4.7-medium` | −1.7% | −6.0% | −19.5% | −19.9% |
| `glm-5p3-high` | −9.2% | −2.5% | −14.3% | −4.9% |
| `deepseek-v41-flash-1017-medium` | −27.4% | −30.0% | −17.8% | −21.3% |

Each model completing one task counts as one session. Under each configuration, each model ran 12 sessions and 62 user turns, totaling 72 sessions and 372 user turns across all six models.

The tasks cover reading by heading, cross-document search, batch replacement, and verifying content after file changes. One task spans 27 user turns; the rest are single-turn tasks or shorter multi-turn conversations.

### 1.2 Metrics and Evaluation Criteria

- Tool rounds: multiple tool calls within the same model message count as one round. A single user turn can contain multiple tool rounds.
- Total tokens: the sum of input, output, cache read, and cache write tokens reported by the client. Counts include tool-discovery overhead and are not amortized over longer sessions. Because different token types have different unit prices, a reduction in token volume does not equal a reduction in cost.
- Reduction: `(baseline total − treatment total) / baseline total`. Per-model results are computed from the summed usage across that model's 12 sessions. Overall results are computed from the summed usage across all 72 sessions rather than averaging per-model reductions.
- 95% interval: paired by model and task, resampling whole sessions with replacement 4,000 times, computing the total reduction on each resample, and taking the 2.5th and 97.5th percentiles.
- Correctness: checked separately for whether files match expected outputs and whether answers contain specified information. The latter check does not evaluate the accuracy of the entire answer.

### 1.3 Interpreting the Results

All six models used fewer tool rounds under both integrations, but fewer rounds do not necessarily mean lower token usage. When `claude-opus-5-5-medium` used MCP, tool rounds dropped from 80 to 77, while total tokens increased by 4.9%. This was the only usage increase in the comparison.

Comparing the two integrations directly, three models had both fewer tool rounds and lower total tokens under CLI, while two models were lower on both metrics under MCP. `gemini-4-neon-medium` had fewer tool rounds under CLI and lower token usage under MCP.

The 95% intervals in the overall results describe reductions relative to the baseline, not the range across the six models. For both metrics, the 95% interval for the difference between CLI and MCP includes zero. With only 12 tasks tested per model, these results do not establish that a given integration is better suited to a particular model.

## 2 Evidence for Design Choices

### 2.1 Session Statistics

One user spent three consecutive days primarily on document work. Out of 3,095 tool rounds during those three days, 1,490 tool rounds were spent locating and reading documents (48%).

Across 598 sessions from the same user, 53.9% of document tokens read came from repeated reads. Because some re-reads verify edits, this share cannot be treated directly as saveable usage.

### 2.2 Encoding Sampling and Block Splitting

The encoding sampling experiment covered 12 legacy encodings. Once the sample reached 256 non-ASCII bytes, expanding the sample further yielded little improvement in detection accuracy. To leave headroom, the default sample takes 512 non-ASCII bytes. For detecting UTF-16 and UTF-32 without a BOM, the first 8 KiB are also inspected for null-byte distribution.

The block splitting experiment removed headings from 146 Markdown documents and used the original heading positions as an approximation of topic boundaries. After validating across language and length groups, the chosen parameters were a 1,000-byte target window on each side of a paragraph boundary, a topic-shift threshold of 0.2, and merge and split thresholds of 500 bytes and 8,000 bytes. Original headings serve only as a reference; reasonable split points do not necessarily have headings.

### 2.3 Fingerprint Granularity and Word-List Copying

In an early read-by-heading experiment, attaching a fingerprint to every block produced an average output of 1,028 tokens per call, compared with 960 tokens when attaching a section fingerprint only to the whole section. Both figures count tool output only using `o200k_base`, which differs from the session totals reported by the client.

A session-replay experiment compared different long-section thresholds. The current implementation keeps six segment digests for sections of at least 4,096 bytes to narrow the range that must be re-read. This threshold comes from the early experiment and does not imply that six segments are optimal for all documents.

A word-list copying experiment asked models to copy fingerprints made of common and low-frequency words. Several low-frequency words repeatedly suffered copying errors. Accordingly, when building the word list, common words are preferred, words mis-copied in the experiment are excluded, and candidate words are then compared by token count across tokenizers.

### 2.4 Edit Mismatches and Correctness

Across 1,665 synthetic mismatches, line-by-line comparison with a fixed line count located the original text with 73.5% accuracy; allowing candidate passages to differ in line count from the original text raised accuracy to 85.5%. Approximate matching provides retry candidates only and never writes automatically.

Location accuracy and final edit accuracy are two separate metrics. In an early offline simulation where four models each completed 60 replacement tasks, each model solved 1 to 4 fewer tasks correctly with fingerpost than with existing tools. Because the simulation and the client evaluation differ in task sets and tools, their correctness rates cannot be combined, nor does a drop in tool rounds imply more accurate edits.

## 3 Limitations and Verification

### 3.1 Boundaries of the Client Evaluation

- In each group, each model was counted once per task. Execution time window and tool versions can affect the comparison.
- The tasks focus on reading and editing documents. Gains may differ with other clients, different session lengths, or code-development workflows.
- The repository does not include raw usage data, per-session records, the task suite, or the interval-computation scripts for this batch. Reductions and 95% intervals cannot be independently recomputed from the summary results alone.

### 3.2 Local Verification

Program behavior and local performance can be verified from the repository root. Neither check invokes a model and neither reproduces the tool rounds or token usage from the client evaluation.

- `cargo test --locked --test integration` checks section location, section fingerprint verification, and whether files remain untouched when edits fail.
- `cargo bench --no-default-features --bench metrics` measures library call latency, including searching and reading in a generated 100 MiB document.
