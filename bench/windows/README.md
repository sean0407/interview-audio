# 在 Windows 上量本機語音辨識

同一批合成語音，讓候選模型各寫一次，看術語寫對多少、多快。

- `clips.tsv`：24 句自編句子（中文 8、中英夾雜 12、英文 4），每句標出要對的術語。沒有真人錄音，聲音檔不放進版本庫。
- 每句用 3～4 個合成聲音唸，共 92 段、332 次術語判斷。合成語音不會唸的字會列出來，不計分；所有模型、所有聲音都寫錯的術語標為「可能唸錯」，另算一份扣掉它們的結果。聲音檔在雲端留一天，讓 Mac 用同一批再寫一次（`examples/write_down.rs`、`measure.py score`）。
- 術語正確率＝寫對的術語數 ÷ 術語總數。不分大小寫、全形半形、標點；英文以整個單字比對，允許斷開（`Type Script`）；簡體先轉成台灣繁體。
- 以說話的速度餵入，兩路同時跑，每路 2 個執行緒。

執行：`.github/workflows/speech-models.yml`，用固定版本並核對雜湊值。只檢查計分方式：`python3 bench/windows/measure.py check`。

## 和 Mac 比（2026-12-28，三邊聽同一批 92 段）

每一欄由誰量：

- **X-ASR**：函式庫的真引擎（`engine::local_from`），用 `examples/write_down.rs`，在 GitHub 的 windows-latest（4 個邏輯處理器），run 52182963046。
- **Mac**：函式庫的真引擎（`engine::apple`），用同一支 `write_down.rs`，在一台 Mac 上，沒有開麥克風；當時電腦還有別的工作。
- **Qwen3-ASR**：沒有做成引擎，用 `measure.py hear`（Python），和 X-ASR 同一次執行、同一台電腦。

三邊都是兩路同時、每 0.1 秒餵一段，字一出現就記時間；原始結果在 `results/`（沒有聲音檔）。

| | X-ASR 480ms int8（採用） | Qwen3-ASR 0.6B int8（備案） | Mac 內建 |
|---|---|---|---|
| 術語正確率，全部（332 次） | 86.4% | 89.5% | 59.3% |
| 　中文（96）／中英夾雜（200）／英文（36） | 82.3%／87.0%／94.4% | 90.6%／87.0%／100% | 80.2%／44.5%／86.1% |
| 整體錯誤率（中文算字、英文算單字） | 6.6% | 5.5% | 16.7% |
| 　中文／中英夾雜／英文 | 5.8%／7.5%／6.3% | 2.9%／8.2%／3.8% | 7.2%／27.4%／6.3% |
| 開始說話到第一個字，95% 的段落在幾秒內 | 1.10 秒 | 8.96 秒 | 0.61 秒 |
| 說完到最後一個字，一半／95%／最慢 | 0.84／1.09／1.17 秒 | 2.41／3.08／3.43 秒 | 0.98／3.31／3.36 秒 |

術語正確率比 Mac 高幾點，括號是 95% 的誤差範圍；標準是「不低於 Mac 5 點」：

| | X-ASR | 判定 | Qwen3-ASR | 判定 |
|---|---|---|---|---|
| 全部 | +27.1（+17.1～+37.1） | 達標 | +30.1（+20.4～+39.5） | 達標 |
| **中文** | +2.1（−6.7～+10.4） | **分不出** | +10.4（−3.1～+20.2） | 達標 |
| 中英夾雜 | +42.5（+33.2～+52.9） | 達標 | +42.5（+30.7～+53.4） | 達標 |
| 英文（只有 4 句） | +8.3（0～+25.0） | 達標 | +13.9（0～+41.7） | 達標 |
| 全部，扣掉疑似唸錯的 `AB test` | +27.4（+17.2～+37.5） | 達標 | +30.5（+20.6～+40.2） | 達標 |

- 純中文只有 8 句、96 次判斷，**樣本太少，分不出** X-ASR 有沒有比 Mac 差超過 5 點。
- 所有秒數**只代表這台雲端電腦**，不代表筆電。
- 扣掉 `AB test`，各分項的判定不變。X-ASR 和 Qwen3-ASR 之間分不出高下（−3.0 點，−9.8～+4.1）。
- 兩個模型都輸出簡體，只轉成台灣的字形（OpenCC `s2tw`），不換詞：說「數據」就寫「數據」。
- 合成語音原本不會唸 8 個字（Django、GitHub、Jira、KPI、Kubernetes、PostgreSQL、Redis、stakeholders），發音是自己補的。

重算：`python3 bench/windows/measure.py score bench/windows/results bench/windows/results/mac.tsv bench/windows/results/engine.tsv`。

## 接進函式庫的引擎

`engine::local()`（`src/x_asr.rs`，Windows、feature `local`）。`tests/x_asr.rs` 用真模型檢查，由 `.github/workflows/local-engine.yml` 執行；一小時長測在 `tests/hour`，由 `speech-hour.yml` 手動執行。

- App 的相依加上 `features = ["local"]`。沒加時，Windows 照舊能編譯，但沒有 `engine::local`；在 Mac 上加不加都一樣。
- 編譯前先下載下表的函式庫壓縮檔，放進一個資料夾，把 `SHERPA_ONNX_ARCHIVE_DIR` 設成那個資料夾。`build.rs` 逐檔核對實際連結的函式庫和複製到執行檔旁的 DLL；沒設、設了 `SHERPA_ONNX_LIB_DIR`、或 `target` 裡殘留的不是同一份，編譯就停下並說明原因。沒設時 `sherpa-onnx-sys` 還是會先自己下載，但編譯一樣會停。
- **發佈版要用乾淨的 `target` 編譯**（新的資料夾，或先 `cargo clean`）。
- **App 的執行檔旁邊一定要有 `onnxruntime.dll` 與 `sherpa-onnx-c-api.dll`。**少了 `sherpa-onnx-c-api.dll`，App 完全開不起來，程式裡來不及顯示任何訊息；少了 `onnxruntime.dll`，可能用到 Windows 系統資料夾裡的另一版。所以要由安裝檔放好並檢查。
- 模型的 `tokens.txt`、`encoder.int8.onnx`、`decoder.onnx`、`joiner.int8.onnx`（共 169 MB）放在執行檔旁的 `speech-model` 資料夾，或用 `engine::local_from(資料夾)`。函式庫不會下載。少檔回 `NoModel`。每次載入都核對 SHA-256，不符回 `Failed` 並說是哪個檔；雲端電腦上多花 0.13 秒（run 52159452481），所以不另外記「上次核對過」。
- 模型在長時間沒人說話之後會漏掉開頭的字：靜音 25 秒後，46 段裡有 8 段漏掉開頭（run 52172482335）。引擎因此每 4 秒沒有字就重新開始，並重聽最後 2 秒。同樣的檢查，沒有這個做法時 20 句漏掉 6 句的開頭（run 52181655264），有了之後 0 句（run 52179924250）。
- 麥克風的句子要和喇叭剛說的話比對，免得把回音當成本人說的。Windows 上最多等到說完後 2.4 秒，和停頓、模型寫字同時進行；比 2.4 秒更晚才寫出來的句子，從寫出來起再等 1 秒。Mac 照舊，每句都從寫出來起最多等 1 秒。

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
| `sha2` 0.11.3（核對檔案） | 33,999 | MIT 或 Apache-2.0 | `820083d430c52864bf834423fc988cbcf61685d6f9d22a765a64e3f6cfe3521c` |
| `ferrous-opencc` 0.4.0（簡轉繁） | 1,278,624 | Apache-2.0 | `07be899468d0b66213a7fc459fc6ac32db79e397892792e73c8526e8863c7078` |
| `ferrous-opencc-compiler` 0.4.0 | 4,351 | Apache-2.0 | `ca6f187e97dbb37fe1e0f047cd74bc6c2f0ac316de56f1b4d691e9154686d5a2` |

測試用的 Python 套件的雜湊值來自 PyPI，見 `requirements.txt`。
