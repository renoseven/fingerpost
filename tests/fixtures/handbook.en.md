🧭 Terminal Handbook (Original test material for checking outlines, search, section reads, fingerprint verification, and local edits. These command-line notes contain no excerpts from third-party copyrighted documentation.)

*Environments: Linux · macOS · WSL · POSIX shells · Interactive terminals and automation scripts*

# Terminal Handbook

Knowing your way around the command line can save time when you troubleshoot a failure, process text in bulk, or verify a build. This handbook follows a typical workday, covering frequent tasks, troubleshooting techniques, and scripting conventions. You can look up individual sections or use the handbook to test navigation by document structure.

- [Preface](#preface)
- [Basics](#basics)
- [Everyday Tasks](#everyday-tasks)
- [Working with Files and Text](#working-with-files-and-text)
- [System Troubleshooting](#system-troubleshooting)
- [Shell One-Liners](#common-one-line-commands)
- [Advanced Techniques](#advanced-techniques)
- [macOS Notes](#macos-notes)
- [Windows Notes](#windows-notes)
- [Further Reading](#further-reading)
- [Usage Notes](#usage-notes)
- [Appendix](#appendix)

Start by learning the names of the tools and when to use them. You don't need to memorize every option. When a problem comes up, check the manual page, try a small example, and verify each step as you go.

On a team, everyone needs to be able to rerun a command and know what output to expect. Put frequently used options in short scripts with clear instructions so nobody has to piece together a long command during a deployment or an investigation.

Related entries sit next to each other so you can find them quickly. Each entry starts with a task, then gives the command and any caveats that matter for that task.

Before reading or editing a long document, check the outline to see where each section starts and ends. Fetch just the text you need by heading or line number. Before replacing a passage, make sure it occurs only once, narrowing the search to a section if necessary.

## Preface

Scope and conventions:

- This handbook is for engineers who regularly develop, build, and troubleshoot software in a terminal. It focuses on reliable combinations of tools available by default on most Unix-like systems.

- Most examples assume an interactive Bash session. The handbook also covers other POSIX-compatible shells and common ways to write Bash scripts for system administration.
- A few examples use lightweight third-party tools in addition to standard system utilities. You can usually install them through your system's package manager.

- Each section covers one topic. Read it straight through or search for a keyword to jump to a specific technique.

- Try unfamiliar options or complex pipelines on a copy of a small directory first. Check the help text and verify what each stage does before using it in production.

- In minimal containers or on older distributions, start with POSIX options. Check tool versions and available extensions if you need more features.

## Basics

- Learn the basic concepts and syntax of Bash. Skim the section headings in `man bash` so you know where to look up variable expansion, quoting, exit status, and job control on any server.

- Get comfortable with at least one terminal text editor so you can find, edit, and save configuration files on a remote host without a graphical desktop.

- Read manual pages with `man` and search their descriptions by keyword with `apropos`. For Bash builtins, use `help` to go straight to the relevant entry.

- Learn to redirect standard input, standard output, and standard error. Use `>`, `>>`, and `<` to control where data goes and `|` to pass output from one command to the next.

- Learn when the shell expands wildcards such as `*`, `?`, and `[a-z]`. Single quotes preserve the literal text inside them, while double quotes allow variable expansion and command substitution.

- Use Bash job control to run a job in the background with `&`, suspend it with `Ctrl-Z`, and list jobs with `jobs`. Resume a job in the foreground or background with `fg` or `bg`, or send it a signal with `kill`.

- Check the exit status of each command. `$?` holds the previous command's status: `0` means success, and a nonzero value indicates failure. Use `&&` and `||` to decide which step runs next.

- Learn how to log in with `ssh` without typing a password, set defaults in `~/.ssh/config`, and forward ports. This saves you from retyping hostnames and options as you switch between development machines.

- Practice everyday file operations with `ls`, `cp`, `mv`, `rm`, `mkdir`, and `find`. Learn how symbolic links and hard links differ when you move or delete files and measure disk usage.

- To diagnose permission failures, learn how `chmod`, `chown`, and `umask` affect permissions and ownership, and how the execute bit on a directory controls access to its contents.

- Inspect environment variables with `env` and set them for child processes with `export`. Check the executable search path with `which` and use `type` to tell whether a name resolves to an alias, a function, or a binary on disk.

- Before deleting files or overwriting them in bulk, preview the affected paths with `echo` or a dry-run option. Check the list before making changes.

- Learn which startup files interactive login shells, non-login shells, and noninteractive scripts read. The differences often explain why a command works in a terminal but can't be found in a scheduled job or pipeline.

## Everyday Tasks

- In an interactive Bash session, press **Tab** to complete commands, paths, and subcommand arguments. Press it twice to list possible completions. This helps prevent typos in long paths.

- Press `Ctrl-R` to search backward through your command history. Press it again to find older matches. Enabling timestamps and filtering out duplicates in Bash makes it easier to retrace your steps later.

- Use these shortcuts to edit a command line: `Ctrl-A` jumps to the start, `Ctrl-E` jumps to the end, `Ctrl-W` deletes the previous word, `Ctrl-U` clears the text before the cursor, and `Alt-.` inserts the last argument of the previous command.

- Type `cd -` to return to the previous directory. This is handy when you switch back and forth to compare build artifacts or logs.

- To edit a long command, set your preferred editor first, for example with `export EDITOR=vim`. Press `Ctrl-X Ctrl-E` to open the current command in the editor. Save and exit to run it.

- If you prefer modal editing, run `set -o vi` for vi-style key bindings. Run `set -o emacs` to restore the defaults.

- Use `cd ~` to return to your home directory and a leading tilde to refer to files there, as in `~/.bashrc`. In standalone scripts, use `$HOME` consistently for the home directory.

- Use `pushd` and `popd` to keep a stack of directories. You can switch between a deeply nested source tree and a temporary test directory without retyping either path.

- When checking temporary test files, use `ls -lt` to see the most recently modified files first or `ls -lS` to see the largest ones first.

- Get a quick overview of a directory tree with `tree -L 2` or `find . -maxdepth 2`. It's faster than repeating `cd` and `ls` at each level, and you can paste the output into a review comment.

- Before clearing old build caches, check the size of each subdirectory with `du -sh *` and the free space on each mounted filesystem with `df -h`. Check inode usage as well.

- While reading a long file or log in `less`, press `/` to search forward, `?` to search backward, and `n` or `N` to move between matches. Press `F` to follow new output as you would with `tail -f`.

- Use `pstree -p` to see the process tree and identify the parent that started a runaway child process.

- Search process names and arguments with `pgrep -af` to avoid picking up the filter command itself in the output of `ps`.

- Give a process a chance to clean up and exit with `pkill` or `kill -TERM`. Use `kill -KILL` only if it stops responding.

- To keep a long task running after you disconnect, use `nohup` with output redirection or run it in a terminal multiplexer.

- Use `ss -tulpn` to list listening TCP and UDP ports along with the process IDs and program names behind them.

- Inspect open sockets and file handles with `lsof`.

- If you can't unmount a filesystem because the device is busy, use `lsof +D` or `fuser` to find processes that still have files open there.

- Keep frequently used safety aliases, prompt settings, and helper functions in `~/.bashrc`. Load it from `~/.bash_profile` as needed so login and non-login sessions behave consistently.

- Keep secret tokens and private keys out of shared shell startup scripts. Store them in separate files with permissions set to `600` and read them only when needed.

- Prune oversized command histories and remove temporary aliases regularly. A long history can slow down your shell, and an old alias can hide a newly installed tool with the same name.

- Use Git to keep configuration files such as `.bashrc` and `.bash_profile` in sync across machines.

- Double-quote variable expansions such as `"$path"` when values or filenames may contain spaces, newlines, or special characters. This prevents word splitting and wildcard expansion from turning one argument into several.

- In Bash scripts, use `set -x` to trace commands after expansion. Enable `set -e` and `set -u` to catch command failures and unset variables, add `set -o pipefail` to detect failures within pipelines, and use `trap` to print a diagnostic on failure:
```bash
      set -euo pipefail
      trap "echo 'error: script aborted, check the command above'" ERR
```

- If a script needs a temporary directory, create a unique one with `mktemp -d` and set `trap 'rm -rf "$tmp"' EXIT` near the start of the script to clean up even if it exits early.

- Declare variables local to a Bash function with `local` so you don't accidentally change a variable of the same name in an outer scope.

- Prefer Bash's `[[ ... ]]` syntax for conditionals. It makes empty values, wildcard matches, and regular expression tests easier to handle safely than the traditional `[ ... ]` syntax.

- To run a command in another directory without changing your current one, use a subshell: `(cd build && make check)`. The directory change ends with the subshell.

- Use brace expansion to create related paths or backup files without retyping the same text, as in `cp config.toml{,.bak}` or `mkdir -p work/{src,tests,logs}`.

- Use parameter expansion for defaults and trimming: `${var:-default}` supplies a fallback for an unset or empty variable, `${file%.md}.txt` replaces a trailing Markdown extension, and `${path##*/}` keeps only the filename.

- To require a script argument, write `target=${1:?missing target path}`. If the argument is missing or empty, the script prints a message and exits with a nonzero status.

- Process substitution, written as `<(cmd)`, lets a command read another command's output as a file. For example, `diff -u <(sort a.txt) <(sort b.txt)` compares sorted input without intermediate files.

- Use a Bash here document such as `cat <<EOF ...` for multiline input. Quote the delimiter as `'EOF'` to keep variable references in the text from expanding.

- To pass a single short line to standard input, use a Bash here string: `cmd <<< "$line"`. This saves you from starting an extra process.

- For long debugging sessions on a remote server, use `tmux` or `screen` to manage multiple windows. You can reattach to the session if the network connection drops.

- Give each `tmux` window a descriptive name, split panes by task, and save key output with a logging plugin or copy mode before it scrolls out of the buffer.

- If you often switch networks or work over a high-latency connection, keep your session in a remote multiplexer so you don't have to rebuild your workspace each time you connect.

- Use a fuzzy finder such as `fzf` to select files, branches, or past commands interactively. A single keystroke can confirm a selection that would otherwise take several rounds of copying and pasting.

- To search filenames or file contents in a large repository, choose tools that respect `.gitignore` so build artifacts don't clutter the results.

- To share static reports or logs in the current directory with colleagues on your local network, start a temporary read-only server with `python3 -m http.server 8000`. Stop it when you're done.

- When passing thousands of filenames to a command, watch for the system limit on total argument length. If the argument list is too long, use `find ... -exec ... +` or `xargs -0` to process files in batches.

- Set the required `PATH` and working directory explicitly in scheduled jobs and automation pipelines. Don't assume a noninteractive shell will load your personal settings.

- Compare directory trees with `diff -ru` to get a unified diff. Use `--exclude` to skip version control and cache directories as needed.

- Use `time` for a quick estimate of runtime and resource use. For a steadier estimate, take the median of several runs so a cold cache on the first run doesn't skew the result.

- To watch a command's output in the terminal and save it for later review, use `cmd 2>&1 | tee run.log`.

- When pasting multiline commands or syncing clipboards, check the terminal's bracketed paste mode and the text's line endings. Otherwise, a partial command may run before you finish pasting.

- Turn long commands you run often into build targets or scripts in the project. Document their inputs and outputs so others can maintain them without relying on your personal notes.

- Before changing a critical configuration file, check your current branch or make a timestamped backup. Even a one-line change is easier to undo when you know exactly where you started.

- If a command behaves unexpectedly, print its arguments in escaped form with `printf '%q\n'` to reveal hidden carriage returns, trailing spaces, or other control characters.

- If a script must run on several Unix distributions, avoid options specific to one version of a tool. Test a minimal example in the target container before merging the change.

- To read wide tables or long lines, use `less -S` to disable wrapping. Scroll horizontally with the left and right arrow keys to keep columns aligned.

- Use `watch -n 2 -d` to refresh a command's output every two seconds and highlight changes. This works well for tracking queue length or file growth.

- Give frequently used directories with long paths short names through environment variables or symbolic links. In documentation and automation scripts, use explicit relative paths that work on other machines too.

- Read the first line and the last few lines of the original error output. The first failure often reveals the cause, while the messages that follow just describe the consequences.

- After a difficult investigation, add the commands you verified and your conclusions to the team handbook while the details are fresh. The next person to see the same symptoms can reuse them.

- When debugging unexpected exits in Bash scripts, save the exit status of each critical step in a temporary variable before deciding whether to roll back or stop. Otherwise, the next cleanup command may overwrite the status.

- Use `fc` to reopen the last command in an editor and run it again. When fine-tuning a long filter, this is faster than recalling the command with the arrow keys and editing one character at a time.

- Read build logs that contain ANSI color sequences with `less -R`. The pager preserves the highlighting instead of displaying raw control characters, making warnings and errors easier to distinguish.

- To build an argument list dynamically, store each argument as a separate array element and expand the array with `"${args[@]}"`. Avoid packing all the options into a single string and relying on word splitting.

- Before running read-only checks on a production host, make sure they won't lock tables, scan the entire disk, or allocate large amounts of memory. Even a diagnostic command can make an incident worse.

- When checking remote logs from your local terminal, run a single command through `ssh` to filter the logs on the remote host. Only the matching lines need to travel over the network.

- On Linux, use `ldd` to list the shared libraries an executable depends on. To check which configuration file a program actually loads, enable its verbose logging at startup.

- When working on several branches at once, keep build scripts, test fixtures, and temporary output in separate directories. This makes stale artifacts easy to remove and helps keep local debugging files out of commits.

- If several steps in a complex command can reuse an intermediate result, save it to a temporary file with a short description. Use that file for later summaries and spot checks.

- For long-running background tools, log timestamps, process IDs, and reasons for exiting. Rotate logs by size so a single file doesn't fill the disk after months of operation.

## Working with Files and Text

- Search for literal strings or regular expressions in source and documentation trees with `rg` or `grep -rn`. Limit the search to relevant file extensions to cut down on false matches.

- For extracting columns, aggregating fields, or computing simple statistics, `awk` is often clearer than several layers of regular expressions. Split each line on a delimiter, sum a column, and format the result in one pass.

- Use `sed` to replace text within lines or extract a range of lines. For in-place edits in cross-platform scripts, account for differences in how GNU and BSD versions handle `-i`.

- Combine `sort` with `uniq -c` and `comm` to count word frequencies, remove duplicates, and compute set unions, intersections, and differences. For ASCII data, setting `LC_ALL=C` can speed up sorting considerably.

- Use `jq` to extract fields, filter arrays, or validate JSON. Regular expressions are a fragile way to parse nested objects.

- When comparing binary files or checking encodings, start with `file`, `wc`, `head`, and `tail`. Inspect the bytes with `od -tx1` or `hexdump -C` to identify byte order marks and line endings.

- Use `iconv` to convert character encodings and `tr -d '\r'` or a dedicated utility to remove carriage returns from Windows CRLF line endings. Spot-check non-ASCII characters before and after conversion.

- To search recursively by name, size, modification time, or permissions, pair `find` and `-print0` with `xargs -0` so filenames containing spaces or quotes pass through intact.

- Use `rsync -avh --progress` to sync local directories or copy large files incrementally. You can rerun an interrupted sync and use `--dry-run` to preview changes before applying them.

- Learn the options for creating, listing, and extracting archives with `tar`. Before extracting, inspect the paths with `tar -tzf` so you don't scatter files across the current directory.

- Before renaming files in bulk in Bash, print each source and destination path in a loop and check for conflicts. Then use `mv -n` to avoid overwriting existing files.

- Split large logs or data files by line count with `split -l` or by size with `split -b`. Reassemble the pieces in filename order with `cat` and verify the result with `sha256sum`.

- Use `truncate -s` to create a sparse test file of a specific size almost instantly. This lets you test chunk boundaries without writing large amounts of data to disk.

- For a line-by-line comparison of two text files, use `diff -u` and adjust the number of context lines as needed. A tool such as `colordiff` or a pager can make the output easier to read.

- To convert Markdown to HTML or another publishing format, use an established converter rather than replacing tags by hand.

## System Troubleshooting

- When debugging an API, use `curl -i` to include HTTP response headers, `curl -sS` to suppress progress while keeping errors visible, and `curl -v` to inspect the handshake. Check redirects and status codes for clues to gateway or certificate problems.

- Check system load, memory use, and disk I/O with `top`, `htop`, `vmstat`, `iostat`, and `free -h`. First determine whether the bottleneck is CPU, memory, or disk.

- Use `ip addr`, `ip route`, and `ss` in place of older networking utilities to inspect local interfaces, routes, and listening sockets.

- To troubleshoot name resolution and connectivity, check the DNS answer with `dig +short`, test whether the target port is reachable with `nc -zv`, and inspect the route hop by hop with `traceroute`.

- Read kernel messages with human-readable timestamps using `dmesg -T`. Fetch the last 100 log entries for a service with `journalctl -u <service> -n 100`.

- If a Linux program seems stuck in a system call, opens the wrong configuration file, or runs into permission problems, trace its file and network operations with `strace -f -e trace=file,network`.

- If disk space is running low but `du` shows no large files, a process may still have a deleted file open. Identify it with `lsof | grep deleted` and restart the affected service when it's safe to do so.

- When checking what a child process inherited on Linux, inspect `/proc/<pid>/cmdline`, `/proc/<pid>/cwd`, and `/proc/<pid>/fd` to see its actual arguments, working directory, and open file descriptors.

- To investigate memory leaks or sudden allocation spikes, track the process's resident set size (RSS) and virtual memory use over time. A trend is more useful than a single snapshot for distinguishing normal cache growth from a persistent leak.

## Common One-Line Commands

- To list the top ten error codes by frequency, filter, sort, and count on one line: `sort errors.log | uniq -c | sort -rn | head -n 10`.

- Compare two sorted lists: `comm -12 a.txt b.txt` shows entries in both lists, and `comm -23 a.txt b.txt` shows entries only in the first.

- Sum the values in the third column of a log or table: `awk '{sum += $3} END {print sum}' metrics.txt`.

- Count source files by extension and list the most frequent extensions first: `find src -type f | sed 's/.*\.//' | sort | uniq -c | sort -rn`.

- Show active configuration lines by skipping blank lines and comments that start with `#`: `grep -Ev '^\s*(#|$)' app.conf`.

- To see just lines 20 through 40 of a text file, run `sed -n '20,40p' report.txt`. This is handy for checking the context around a reported failure.

- Find the 20 largest files in the current directory and its subdirectories: `find . -type f -exec du -h {} + | sort -rh | head -n 20`.

- Save checksums for all `.md` files in the current directory with `sha256sum *.md > checksums.sha256`. Use `-c` to verify them later.

## Advanced Techniques

- When a pipeline runs several independent tasks, use `xargs -P` to limit how many run at once. This lets you use multiple cores without overloading the machine.

- Separate arbitrary paths with NUL bytes using `-print0`, `-0`, or `--null` so spaces and newlines in filenames never break parsing.

- Learn to use the `ssh` jump host option `-J` and reuse connections with `ControlMaster`. Both are useful when you frequently run short commands on the same hosts and want to avoid repeated handshakes.

- For reproducible script output across hosts, set the time zone with `TZ=UTC` and the sorting locale with `LC_ALL=C`.

- Use `flock` to put a file lock on a scheduled job or batch script so a new run can't interfere with one that's still in progress.

- Many tools switch to block buffering when standard output goes to a pipe. For live monitoring, use `stdbuf -oL` to restore line buffering.

- When debugging a complex `make` or CI build script, print the key variables and full commands first. Reproduce the problem in a minimal directory so you don't have to wait for a full build on every attempt.

- Store multilingual documentation and localization resources as UTF-8 without a BOM and use LF line endings. Convert them only when a legacy tool requires it.

- To update a critical configuration file, write the new contents to a temporary file and rename it atomically. A power failure or a killed process won't leave the target file half written.

- Create a checklist for recurring diagnostics. Collect version numbers, configuration paths, relevant log excerpts, and steps to reproduce the problem so others can help narrow it down quickly.

## macOS Notes

- macOS ships with BSD versions of utilities such as `sed`, `date`, and `stat`. Some options differ from their GNU counterparts, so test cross-platform Bash scripts with both versions.

- Use `pbcopy` and `pbpaste` to send command output to the clipboard or pipe copied text into a filter.

- Run `open .` to open the current directory in Finder or `open report.html` to preview a local report in your default browser.

- On macOS, use `lsof -iTCP -sTCP:LISTEN -nP` to see which processes have TCP ports open for listening.

- If you rely on newer GNU features, install prefixed versions of the tools through a package manager. Replacing system utilities directly can break third-party scripts.

## Windows Notes

- Watch for three common differences when running command-line tools on Windows: path separators, case-insensitive filesystems, and CRLF line endings by default.

- Use consistent line endings for text files in the repository. Join path components explicitly in cross-platform scripts instead of hardcoding backslashes or drive letters.

- When running Unix-style scripts in Bash on Windows, check how native paths map to mount points and how each filesystem handles execute permissions.

### Working in WSL

- WSL provides a terminal environment much like native Linux. Builds and file searches are usually much faster when you keep source code on the Linux filesystem instead of a mounted Windows drive.

- In WSL, you can run the Linux toolchain directly and call Windows executables as needed. When mixing the two, check for differences in environment variables and line endings.

### Terminals and Encoding

- Use the UTF-8 code page in modern terminals to keep non-ASCII characters in paths, logs, and command output readable in the console.

- Before processing older documents from different editors, check for a UTF-8 BOM or UTF-16 encoding so you don't mistake a byte order mark for part of the text.

### Alternative Tools

- If a full Linux subsystem isn't practical, MSYS2 or the terminal environment bundled with Git provides many familiar POSIX text utilities.

- When running cross-platform Rust tools in Command Prompt and PowerShell, account for differences in quoting and escaping. Use `--` to separate options from positional arguments that begin with a hyphen.

## Further Reading

- GNU Bash Reference Manual: A comprehensive reference for shell expansion, redirection, job control, and traps.

- POSIX Shell Command Language: The standard to consult when checking how portable scripts should behave.

- ShellCheck rules: Static checks that catch missing quotes, fragile command chains, and other common scripting mistakes before you run a script.

- The `man` pages and `info` documents shipped with your distribution: Local references for the versions of the tools installed on your system.

## Usage Notes

- This handbook is original material written for project tests and demonstrations. Headings at several levels, sections of varying lengths, code blocks, and keywords spread across sections make it possible to repeat search and editing tests offline using Bash command-line examples.

- When adding edge cases, keep the existing section structure clear. Avoid importing text of unknown origin or material subject to copyleft terms.

## Appendix

- This file is maintained as part of the `fingerpost` test suite and uses the same dual license as the main repository: `MIT OR Apache-2.0`.

- The file uses UTF-8 without a BOM and LF line endings.
