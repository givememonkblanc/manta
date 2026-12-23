# Manta KPI evaluation

The Hard v1 summary reports `completion_by_deadline` at 25%, 50%, 75% and 100% of the configured CLI time limit. Only normal exits that passed acceptance count. All scheduled tasks remain in the denominator, including timeouts and unstarted tasks. The deadline gate stays unscored until both runs are complete.

The native pilot runs the reference and candidate once per task against the same OpenAI-compatible model. The four Python fixtures cover a bug fix, a feature, a refactor and test writing. Each run starts in a new repository with a fresh Manta configuration and session directory. The first version alternates by task. The agent sees the prompt and starter files. The harness keeps the acceptance program outside its workspace until scoring. This is a trusted local evaluation, not a sandbox for untrusted suites.

Use distinct Manta binaries built with the same Cargo profile and lockfile. Supply the API key through the provider environment. The runner prints JSON Lines containing the binary and suite digests, CLI outcome, acceptance verdict, elapsed CLI time and reported token usage. A missing usage figure means unknown. The step and wall-time limits are per attempt. Calls to the scorer are excluded from agent time.

```sh
python3 scripts/measure-coding.py --suite eval/pilot.json \
  --reference /path/to/reference/rustcode --candidate /path/to/candidate/rustcode \
  --model "$MANTA_EVAL_MODEL" --url "$MANTA_EVAL_URL"
```

A pass requires a successful CLI exit, the original regression tests, the workspace tests and the held-out check. The refactor also has a structural check. For the test-writing task, the added tests must pass on the original code and detect each of three separate mutations. The four fixtures are a pilot. The 100-task field KPI requires 25 distinct tasks per category, each with frozen acceptance criteria.

Compare the median elapsed times on tasks that both versions passed. Include failed attempts when dividing total cost by the number of successes. Self-hosted inference requires a measured operating cost or an agreed billing rate to convert usage to money.

```sh
python3 scripts/measure-local-nodes.py
```

The local throughput benchmark builds a Hub, four virtual node processes and the M1 integration-test binary. After warm-up it sends 24 shell jobs per round through the Hub API, with one in-flight job per active node. Each job must pass every test in the binary. It repeats each configuration three times and reports median passed jobs per second. Compile time and warm-up are excluded. All nodes share one host and these jobs invoke no model.

## Ryzen and Windows physical pair

The physical runner uses a real Manta Hub and native x86-64 Manta node binaries on the two target machines. Each job runs all ten agent regression tests from the same revision, with a single test thread. These tests use a scripted model. This measurement covers distributed regression work and excludes live model inference.

Build both platforms with `bash scripts/build-physical-pair.sh <artifact-directory>` on Linux with the `x86_64-pc-windows-gnu` Rust target and MinGW linker installed. Build the host's Hub with `cargo build --locked -p rustcode-hub`. Start the controller with Python 3 and the `websockets` legacy API (validated with 10.4).

```sh
python3 scripts/measure-physical-pair.py --hub "$PWD/target/debug/rustcode-hub" \
  --artifacts "$MANTA_PAIR_ARTIFACTS" --output "$MANTA_PAIR_REPORT" \
  --bind "$CONTROLLER_TAILSCALE_IP" --ryzen "$RYZEN_TAILSCALE_IP" --windows "$WINDOWS_TAILSCALE_IP"
```

On each selected machine, download its archive from the controller's port 17791, extract it, and run `sh start.sh` on Ryzen or `start.cmd` on Windows. Only the assigned Tailscale source address can fetch each package. The gateway forwards a single fixed regression command. The Hub's authenticated control API listens on loopback. Closing the launcher stops participation.

After both warmups pass, the controller rotates Ryzen alone, Windows alone and both together. Each configuration receives 24 jobs per round for three rounds. Each node handles one job at a time. The report records per-node attempts and passes, elapsed seconds, successful jobs per second, and two-node speedup relative to the faster individual machine. Startup, download and warmup time are excluded. An incomplete run keeps its status, partial rounds and expiration time in the JSON file.

### Direct physical regression measurement (2026-12-20)

The Ryzen and Windows peers also ran the packaged test binaries directly. One job runs `agent::tests:: --test-threads=1` and passes when the process exits 0 and reports ten passing tests. Each peer reports its UTC start and end for each batch. For a simultaneous round, divide the total number of successful jobs by the interval from the earliest start to the latest finish, and check that the two execution intervals overlap. Compare median rates across three rounds; exclude warmups. The direct measurement does not include Hub dispatch or model inference. [Peer timings and results](physical-local-pair-2026-12-20.json).

## 고난도 평가 데이터

[고난도 평가 v1](hard-v1/README.md)에 코딩 과제, 성능 비교용 작업 큐, 복구·권한 시나리오와 실제 Rust 저장소 회귀 과제를 수록했다.

## Native agent runtime

[2026-12-20 implementation checks](harness-runtime-2026-12-20.json) use the Linux debug binaries. The [original baseline](harness-baseline-2026-12-20.json) used a release build. Compare functional outcomes across the two builds. Compare latency only within a single build.

```sh
cargo test --workspace --locked --offline -j 2
out=$(mktemp -d)
export XDG_DATA_HOME="$out/data"
python3 -B eval/probe-agent-guardrails.py target/debug/rustcode
for i in 1 2 3; do
  python3 -B eval/probe-graph-compaction.py target/debug/rustcode > "$out/compaction-$i.json"
done
python3 -B eval/probe-hub-approval.py target/debug/rustcode-hub
python3 -B eval/measure-graph-latency.py target/debug/rustcode --rounds 20
python3 -B scripts/measure-verification-loop.py target/debug/rustcode --check-reef --out "$out/verification.json"
python3 -B scripts/measure-commit-recovery.py target/debug/rustcode --graph --out "$out/recovery.json"
```

The approval probe uses Python websockets 10.4 and a local virtual device. The timing probe alternates one and three admitted readers after warm-up. Each trial starts the native CLI and uses the same six read-only tasks in three independent two-stage chains. Each loopback inference waits 40 ms. The harness checks dependency order, exact node output, concurrency and duplicate requests. It fails on any mismatch. The reported wall times include startup and session persistence. The nominal 80 ms critical path excludes those costs. This measures scheduling overhead under synthetic load. Physical device throughput, real inference speed, monetary cost and the frozen general shell recovery KPI require separate trials.

## Native context replay

[2026-12-21 results](native-context-2026-12-21.json) compare Linux debug binaries using a local scripted OpenAI-compatible endpoint. Each run starts 100 native CLI processes in one temporary session. The second turn reads a file containing a Korean calibration record, the third delegates a scoped task, and the last asks about the record after 96 distractor turns. The endpoint checks the outgoing messages. It supplies predetermined responses and never grades the answer.

| Configuration | Total HTTP request body bytes | Final request bytes | Calibration record visible |
| --- | ---: | ---: | --- |
| Previous binary | 10,685,470 | 206,376 | No |
| Current default | 10,728,582 | 206,864 | Yes |
| Current with 8,192 estimated input tokens | 3,035,214 | 32,366 | Yes |

The new default retains more evidence at a 0.4% increase in total bytes on this fixture. The tighter budget cuts total bytes by 71.6% versus the previous binary. This single scripted task does not measure billed tokens, general recall, task success or reread frequency. All runs kept all 100 saved user turns and the original file result. The child received neither the parent goal nor its automatic memory section. The bounded run also checks that an impossible one-token budget makes no HTTP request.

```sh
python3 -B eval/probe-context.py target/debug/rustcode --reference /path/to/previous/rustcode
```
