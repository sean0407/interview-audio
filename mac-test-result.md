# Mac test result

NOT A MAC

Tested commit: `8d8fac774c9121474b90009d72f838a0c1c2f973`

`uname -s` output: `Linux`

The host is not Darwin, so the remaining steps were skipped.

## Step results

| Step | Command | Exit code | Time |
| --- | --- | --- | --- |
| uname | `uname -s` | 0 | <1s |
| 1 | `git rev-parse HEAD; sw_vers; xcodebuild -version` | skipped | skipped |
| 2 | `rustup toolchain install 1.101.0 --profile minimal && rustup default 1.101.0` | skipped | skipped |
| 3 | `cargo test --locked` | skipped | skipped |
| 4 | `cargo test --release --locked --lib two_hours -- --ignored` | skipped | skipped |
| 5 | `cargo test --release --locked --lib release_build` | skipped | skipped |

No `test result` lines.
No `SKIPPED` lines.
No failed tests.

FAIL
