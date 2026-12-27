# 在 Windows 上量本機語音辨識

同一批合成語音，讓候選模型各寫一次，看術語寫對多少、多快。

- `clips.tsv`：24 句自編句子（中文 8、中英夾雜 12、英文 4），每句標出要對的術語。沒有真人錄音，聲音檔不放進版本庫。
- 每句用 3～4 個合成聲音唸，共 92 段、332 次術語判斷。合成語音不會唸的字會列出來，不計分；所有模型、所有聲音都寫錯的術語標為「可能唸錯」，另算一份扣掉它們的結果。聲音檔在雲端留一天，讓 Mac 用同一批再寫一次（`examples/write_down.rs`、`measure.py score`）。
- 術語正確率＝寫對的術語數 ÷ 術語總數。不分大小寫、全形半形、標點；英文以整個單字比對，允許斷開（`Type Script`）；簡體先轉成台灣繁體。
- 以說話的速度餵入，兩路同時跑，每路 2 個執行緒。

執行：`.github/workflows/speech-models.yml`，用固定版本並核對雜湊值。只檢查計分方式：`python3 bench/windows/measure.py check`。

## 和 Mac 比（2026-12-28，三邊聽同一批 92 段）

GitHub 的 windows-latest（4 個邏輯處理器），兩路同時；Mac 是系統內建辨識，一路，沒有開麥克風。

| | X-ASR 480ms int8（採用） | Qwen3-ASR 0.6B int8（備案） | Mac 內建 |
|---|---|---|---|
| 術語正確率，全部（332 次） | 86.7% | 89.8% | 58.7% |
| 　中文（96）／中英夾雜（200）／英文（36） | 84.4%／86.5%／94.4% | 93.8%／86.0%／100% | 80.2%／43.5%／86.1% |
| 整體錯誤率（中文算字、英文算單字） | 6.6% | 5.9% | 16.9% |
| 開始說話到第一個字，95% 的段落在幾秒內 | 1.11 秒 | 8.75 秒 | 0.66 秒 |
| 說完到最後一個字，一半／95%／最慢 | 0.83／1.08／1.17 秒 | 2.34／2.93／3.20 秒 | 1.08／3.29／3.41 秒 |

術語正確率比 Mac 高幾點，括號是 95% 的誤差範圍；標準是「不低於 Mac 5 點」：

| | X-ASR | 判定 | Qwen3-ASR | 判定 |
|---|---|---|---|---|
| 全部 | +28.0（+17.5～+38.7） | 達標 | +31.0（+20.7～+41.2） | 達標 |
| 中文 | +4.2（−5.7～+13.0） | 分不出 | +13.5（−2.3～+25.0） | 達標 |
| 中英夾雜 | +43.0（+32.4～+54.7） | 達標 | +42.5（+28.9～+55.3） | 達標 |
| 英文（只有 4 句） | +8.3（0～+25.0） | 達標 | +13.9（0～+41.7） | 達標 |
| 全部，扣掉疑似唸錯的 4 個術語 | +29.4（+18.4～+40.9） | 達標 | +30.4（+19.3～+41.2） | 達標 |

- 扣掉那 4 個術語，各分項的判定也不變。X-ASR 比 Qwen3-ASR 低 3.0 點（−10.7～+4.3），分不出高下。
- 疑似唸錯的 4 個是「到職日」、`AB test`、`outage`、`monitoring`。這一批裡，Qwen3-ASR 寫對了 3 次「到職日」、各 2 次 `outage` 與 `monitoring`，所以這三個多半是 X-ASR 自己不會；三邊、四個聲音都寫錯的只剩 `AB test`。
- 兩個模型都輸出簡體，表中是轉成台灣繁體之後的結果。Qwen3-ASR 是一句說完才開始寫，所以第一個字很晚。
- 第一次測量（另一批聲音）：X-ASR 86.7%、Qwen3-ASR 88.3%；最高記憶體（含 Python）312 MB 與 1,785 MB；載入 4.7 與 3.4 秒。
- 合成語音原本不會唸 8 個字（Django、GitHub、Jira、KPI、Kubernetes、PostgreSQL、Redis、stakeholders），發音是自己補的。

## 接進函式庫的引擎

`engine::local()`（`src/x_asr.rs`，Windows、feature `local`）在雲端 Windows 上，用另一批同樣的句子、一路：術語 86.4%，整體錯誤率 6.7%，說完到最後一個字 95% 在 1.14 秒內。一場對話裡，說完到定稿：對方 1.3 秒，麥克風 2.6 秒（多等 1 秒判斷回音）。`tests/x_asr.rs` 用真模型檢查，由 `.github/workflows/local-engine.yml` 執行。

使用方式：

- App 的相依加上 `features = ["local"]`。沒加時，Windows 照舊能編譯，但沒有 `engine::local`；在 Mac 上加不加都一樣。
- 編譯前先下載下表的函式庫壓縮檔、核對 SHA-256，放進一個資料夾，並把 `SHERPA_ONNX_ARCHIVE_DIR` 設成那個資料夾。**沒設的話，`sherpa-onnx-sys` 會自己上網抓，而且不核對。**
- App 的執行檔旁邊要放 `onnxruntime.dll` 與 `sherpa-onnx-c-api.dll`。Windows 的系統資料夾可能有另一版 `onnxruntime.dll`，旁邊沒放就會用到那一個。
- 模型的 `tokens.txt`、`encoder.int8.onnx`、`decoder.onnx`、`joiner.int8.onnx`（共 169 MB）放在執行檔旁的 `speech-model` 資料夾，或用 `engine::local_from(資料夾)`。函式庫不會下載：少檔回 `NoModel`，大小不對回 `Failed`。

## 限制

- 合成語音清楚、沒有雜音，中文聲音不是台灣口音；真人通話通常會更差。
- 只有 24 句，同一句的幾個聲音常一起對或一起錯，差幾個百分點不代表有差別。兩個模型之間的差距就在這個範圍內。
- 合成聲音是大陸口音，可能對 X-ASR 有利、對 Mac 的台灣中文辨識不利；和 Mac 的差距換成台灣真人說話會是多少，還不知道。
- **一般筆電的速度：未驗證。**雲端電腦不是筆電，上面的秒數不能代替。

## 下載的檔案

前四個來自 `github.com/k2-fsa/sherpa-onnx` 的 releases，SHA-256 與 GitHub 公布的一致。

| 檔案 | 用途 | 大小（bytes） | 授權 | SHA-256 |
|---|---|---|---|---|
| `sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-lib.tar.bz2` | 引擎 | 8,720,908 | Apache-2.0；內含 ONNX Runtime，MIT | `895a0160132486804490370626028fc97eac9c2fa3fcf6284b838ebbe4d15050` |
| `sherpa-onnx-x-asr-480ms-streaming-zipformer-transducer-zh-en-punct-int8-2026-06-05.tar.bz2` | 引擎的模型 | 133,895,136 | Apache-2.0（Gilgamesh-J/X-ASR） | `fa5f63d618e5a01526e275a358bb7772e403f84808a4769fba52cffd8160bf74` |
| `sherpa-onnx-qwen3-asr-0.6B-int8-2026-03-25.tar.bz2` | 只用來比較 | 878,702,423 | Apache-2.0（Qwen/Qwen3-ASR-0.6B） | `393f8a14e2f5fb96746aaab342997a40641001fbd5bf9592a080a8329178ee96` |
| `kokoro-multi-lang-v1_1.tar.bz2` | 只用來合成測試語音 | 364,828,737 | Apache-2.0（hexgrad/Kokoro-82M-v1.1-zh） | `6875844c082121da6e448dcb1e7f22f579042589e48611907a7d4913e88bed62` |

Rust 套件來自 crates.io，雜湊值與其他間接相依記在 `Cargo.lock`（全部是 MIT、Apache-2.0、BSD 這類可商用的授權）：

| 套件 | 大小（bytes） | 授權 | SHA-256 |
|---|---|---|---|
| `sherpa-onnx` 2.0.4 | 64,906 | Apache-2.0 | `94bbe65b8f630a618f47a4dd3a38719059723ea11a7500cb92348f76dc491b85` |
| `sherpa-onnx-sys` 2.0.4 | 45,443 | Apache-2.0 | `1ee2ef90bb91b86238e1a5537c3bd054819019e4e6bb9bd0a8bb15f597348cd9` |
| `ferrous-opencc` 0.4.0（簡轉繁） | 1,278,624 | Apache-2.0 | `07be899468d0b66213a7fc459fc6ac32db79e397892792e73c8526e8863c7078` |
| `ferrous-opencc-compiler` 0.4.0 | 4,351 | Apache-2.0 | `ca6f187e97dbb37fe1e0f047cd74bc6c2f0ac316de56f1b4d691e9154686d5a2` |

測試用的 Python 套件的雜湊值來自 PyPI，見 `requirements.txt`。
