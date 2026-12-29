# 共用聲音元件：介面約定

給兩個桌面 App 用的 Rust 函式庫：收音、分辨來源、本機語音辨識。Mac 先做，Windows 之後補同一套介面。改這份要先經總控，並同時改約定測試。

## 不變的規則
1. 聲音只在記憶體，不寫檔、不上傳。沒有任何網路連線，唯一例外是作業系統自己下載語音模型。
2. 沒有呼叫 `start` 就不開麥克風、不收系統聲音。`stop` 或丟棄後 2 秒內停止收音，系統的收音指示要消失；`stop` 為了等最後幾句話可以晚一點返回。
3. 任何一路失敗都用事件告知，不當掉、不卡住呼叫端。事件沒人收時不無限累積。

## 介面
```rust
pub enum Lang { ZhTw, EnUs }
pub enum Speaker { Theirs, Mine, Room }          // 系統聲音、麥克風、同一支麥克風裡分不出是誰
pub struct Span { pub start: f64, pub end: f64 } // 從 start() 起算的秒數，兩路共用同一個時間軸

pub enum Event {
    Downloading,                                  // 語音模型下載中
    Ready(Speaker),
    Partial { speaker: Speaker, text: String, span: Span }, // 會被同一路的下一個 Partial 或 Final 取代
    Final   { speaker: Speaker, text: String, span: Span }, // 不再改；每一路依時間先後
    Lang { speaker: Speaker, lang: Lang, from: f64 }, // 這一路已換成新語言；from 之後的舊文字全部作廢，由新語言重新給
    LangFailed { speaker: Speaker, lang: Lang },     // 這一路換不成，照舊語言繼續
    Lost { speaker: Speaker, why: Why },          // 這一路停了，另一路繼續
    Stopped,                                      // 最後一個事件
}
pub enum Why { NoPermission, NoDevice, NoModel, Failed(String) }

pub enum Input {
    Call { mic: Option<String> },                 // 系統聲音＝Theirs，麥克風＝Mine；過濾喇叭回音
    Room { mic: Option<String> },                 // 一支麥克風＝Room
    Sides { theirs: Source, mic: Mic },           // 兩路各自指定；theirs＝Theirs，麥克風＝Mine；過濾喇叭回音
    Samples { theirs: Vec<f32>, mine: Vec<f32>, realtime: bool }, // 測試用，48 kHz 單聲道
}
pub enum Mic { Off, Default, Id(String) }         // Call、Room 的 None 是「電腦預設的麥克風」，不是不開
pub enum Source { Computer, Fed(Fed) }            // 電腦播放的聲音；由 App 即時餵
pub struct Level { pub speaker: Speaker, pub span: Span, pub peak: f32 } // 最多 20 毫秒裡最大的樣本，0 到 1

pub fn fed() -> (Feeder, Fed);                    // App 拿 Feeder，Fed 交給 Source::Fed
pub const AHEAD: f64 = 2.0;                       // 最多先餵幾秒
pub const LATE: f64 = 0.2;                        // 晚到這麼多秒以內，仍緊接上一段
pub enum Refused { TooFast, Over }                // 那一段完全沒收
impl Feeder {
    pub fn push(&self, samples: &[f32]) -> Result<(), Refused>; // 48 kHz 單聲道；不等待
    pub fn finish(self);                          // 不再有聲音；丟棄 Feeder 也一樣
}
pub struct Session { /* … */ }
impl Session {
    pub fn start(input: Input, lang: Lang, engine: Arc<dyn Engine>) -> Result<Session>;
    pub fn events(&self) -> &Receiver<Event>;
    pub fn set_lang(&self, lang: Lang);           // 新語言追上了才交接；最後 10 秒內的話用新語言重聽，還沒定稿的那一句從頭重聽（最多 30 秒）；失敗就照舊
    pub fn set_lang_from_now(&self, lang: Lang);  // 同上，但不重聽、不收回任何舊句子
    pub fn levels(&self) -> Vec<Level>;           // 上次呼叫之後的音量；不等待
    pub fn now(&self) -> f64;                     // 從 start() 起算的秒數，和文字、音量同一個時間軸
    pub fn stop(self) -> Vec<Event>;              // 交出剩下的事件，含 Stopped
}
pub trait Engine: Send + Sync {
    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>>;
    fn load_timeout(&self) -> Duration { 30 秒 }
    fn catch_up_timeout(&self) -> Duration { 15 秒 }
    fn load_buffer(&self) -> Duration { 120 秒 }
    fn words_stay(&self) -> bool { false }              // 寫出的字不收回，而且前面的字都已寫出
}
pub trait Hearing: Send {
    fn push(&mut self, samples: &[f32]) -> Result<()>;  // 48 kHz 單聲道；跟不上時丟出錯誤，不卡住
    fn poll(&mut self) -> Vec<Heard>;                   // 不等待
    fn finish(self: Box<Self>) -> Vec<Heard>;           // 最多等 4 秒
}
pub enum Heard { Downloading, Ready, Partial(String, Span), Final(String, Span), Failed(Why) }
```
- 時間：`Heard` 的 `Span` 從那個 `Hearing` 收到的第一個樣本起算，由 `Session` 換算成共用時間軸。`Samples` 第 i 個樣本就是第 i/48000 秒；放完不會自動結束。
- 換語言：`Event::Lang` 的 `from` 是重聽的起點，不早於「真正交接那一刻」的 10 秒前，也不切在一句話中間；例外：換語言時，或新語言開始重聽時，還沒定稿的那一句，就算到交接那一刻已經是 10 秒前開始的，也從那一句的開頭重聽，`from` 就是它的開頭，最早到新語言開始重聽那一刻的 30 秒前；開頭在重聽範圍內的，不論追多久才交接，整句都由新語言給（例外：等滿 15 秒；或舊語言在那一句還不到 10 秒時就壞掉，已寫出的舊文字留下，新語言從它的結尾接著聽，不少字），追上之前舊語言把它定稿了也一樣；10 秒前已經定稿的句子不重聽；追得慢時 `from` 要跟著往後移，更早的舊文字留著，新語言在 `from` 之前的字不送；`from` 剛好是一句留下的舊文字結尾時，新語言的句子在它結尾之前就開始、又只超出 0.5 秒以內的視為同一句，不送；從結尾才開始的（例如緊接著說的「對」）是另一句，一定要送。寧可重複，不可少字。收的人把這一路 `start >= from` 的舊文字丟掉。扣掉作廢的，每一路的 `Final` 仍然依序且不重疊。還沒定稿的 `Partial` 在換手時作廢；但等滿 15 秒才交接、`from` 是現在時，舊語言還沒定稿的 `Partial` 直接當成 `Final` 送出，不能少字。兩路各自換；一路失敗時那一路照舊，另一路照換。
- 不能少字：新語言重聽的這段時間，舊語言繼續聽、繼續送。重聽範圍內有舊文字時，要等新語言的 `Partial` 或 `Final` 聽到最後一句舊文字的結尾（容許差 0.5 秒），才送 `Lang`，接著立刻送新文字；沒有舊文字就直接交接。從開始重聽起算 15 秒還沒追上（不論有沒有聽到字），就從現在交接（`from` 是現在的時間，不作廢任何文字）。這種交接之後，新語言補來的字用真正的時間，可以早於 `from`，但不早於最後一句留下的舊文字結尾；整句都在那之前、或在那之前開始而只超出 0.5 秒以內的，視為同一句，不送；超出更多的照送、開始時間貼齊。已知限制：那一句可能重複一部分。有沒有追上只看新語言目前還有效的字，被收回或改短的 `Partial` 不算。追上之前就停止：不送 `Lang`，留下舊語言的文字；舊語言那時已經壞掉的，舊文字留著，新語言聽到的字照「從現在交接」的規則接在後面。追上之前新語言壞掉：`LangFailed`，照舊。追上之前舊語言壞掉：等新語言接手，新的也不行才 `Lost`（這時不另送 `LangFailed`）。
- 第一次載入：還沒 `Ready` 前的聲音最多留 2 分鐘，載入好之後從頭補聽，不能少字；超過 2 分鐘還沒好，那一路 `Lost`，不能默默丟掉。補聽期間換語言：舊語言要把補聽的那段寫完才交接，寫完是指它的字已到那段的結尾，或全部餵完後連續 4 秒沒有新字；等滿 `catch_up_timeout` 就先呼叫舊語言的 `finish` 拿到剩下的字再交接。還沒 `Ready` 就換語言、新語言先好的，由新語言從頭聽，這時它在 `from` 之前的字照送。App 要在開場前先把模型下載好。
- 載入逾時：`open` 之後 30 秒沒有 `Ready`、`Failed` 或 `Downloading`（每次 `Downloading` 重新計時），當作失敗；之後再要同一種語言要重新開。
- `Hearing` 要遵守：還沒收到聲音也要能給 `Ready`；`push` 要能一次吃下 10 秒的聲音，也要能收下最多 2 分鐘的連續積壓（一次 10 秒、不等它消化）而不出錯、不少字；丟棄要馬上返回，慢的清理放到背景；下載中至少每 10 秒給一次 `Downloading`。都寫進 `tests/contract.rs` 裡給真引擎用的那一套檢查。
- 聲音平常每一路只留最後 10 秒；有一句超過 10 秒還沒定稿時才留到那一句的開頭，最多 30 秒，定稿後就放掉（等模型載入、等引擎跟上時另計）。一次最多給引擎 10 秒。
- 重聽越長，換得越慢：在雲端的 Windows 電腦上量到，兩路一起換、另一路安靜，重聽 10 秒約 2 秒換好，26 秒約 6 秒；一般筆電沒量過。
- 已知限制：新語言開始重聽時，一句話已經講超過 30 秒還沒定稿，或舊語言太晚才寫出它、開頭的聲音已經沒留，就不能整句重聽：舊語言已寫出的部分直接定稿留下，新語言從那裡接著聽，不少字，但那一句前後是兩種語言。
- 送出過的 `Partial` 後來判定是回音，或定稿是空白時，送一個空字的 `Partial`，收的人把那一路還沒定稿的字清掉。定稿正常時不送。
- `set_lang` 之後每一路一定收到 `Lang`、`LangFailed` 其中一個，除非被更新的 `set_lang` 取代，或那一路已經 `Lost`、整場已停止。
- 要換的就是目前的語言（包括還沒換好就切回來）：立刻送 `Lang`，`from` 是現在的時間，不重開辨識、不作廢任何文字。被取代的 `set_lang` 不送任何事件。
- 對方有聲音時，麥克風的 `Partial` 也會等，最多 1 秒；對方安靜超過 1 秒就不等。
- 使用者真的說的話不能被當成回音刪掉：短句（6 個字以內；英文一個單字算一個字）只有在這一場實際量到喇叭回音時（麥克風收到對方聲音的回音，或已有一句長的幾乎一字不差）才能只憑字面判斷；戴耳機、沒有回音時不刪。英文以整個單字比對，`no` 不等於 `know`。長句要照順序比對，不能只看用過哪些字；多了或少了否定詞、多出有意思的字、順序變成問句都不是回音，但多或少「的、了、a、an、the」和語助詞只算小差異（`I do agree` 對 `I do not agree`）；沒量到回音時要幾乎一字不差才算。單獨一個長的英文單字，有量到回音而且完全相同才算。
- 回音：`Samples` 與 `Call` 都過濾。麥克風的句子可能比系統聲音早定稿，要等到能判斷才送出，最多多等 1 秒。引擎的 `words_stay` 是 true 時（Windows 的 `engine::local()`），對方那一路的字已超過這句結尾 0.2 秒，或寫完之後到那時都沒有聲音，就不再等；其他引擎（Mac）照等。擋住回音優先於快：對方有聲音卻一直沒有寫出字（音樂、雜音、電腦太慢）時仍等滿 1 秒，定稿可能超過說完後 3 秒。樣本原樣交給辨識，可以換成靜音，不能縮放。只有量到麥克風音量跟著對方聲音起伏才能靜音；量到之後要持續確認：對方在說話而麥克風連續幾秒對不上（例如換成耳機、調小音量），就立刻停止靜音，短句也不再只憑字面刪；最久 120 秒（真正的時間）要重新量到一次。還沒量到之前（約需 3 秒對方的聲音）原樣放行，回音文字靠比對擋。已知限制：開頭這幾秒，短的回音可能漏出來。
- 關閉：兩路同時收尾。`stop` 從呼叫到返回最多 5 秒，包括收集剩下的事件；按下停止後 4 秒內給出的話都要送到；停止後 `open` 才失敗，或等到上限（4.5 秒）還沒返回的那一路，要在 `Stopped` 之前送 `Lost`，不能默默丟掉聲音；等 `finish` 的時候，麥克風已定稿、還在等回音判斷的句子照常放行，不能消失。直接丟棄時不等最後的話，2 秒內返回。引擎卡住的 `open` 或 `finish` 停不掉，留在背景，它一返回就清乾淨，不能再送事件，也不能抓著聲音或其他資源；其他執行緒 8 秒內都要結束。引擎自己要保證 `open` 與 `finish` 會返回。
- 每一段聲音都要有人交代：停止時，某一路只要有一段收到的聲音沒有任何引擎聽完（引擎壞掉、`finish` 逾時或失敗、還沒開好、卡在 `push` 或 `poll`、超過保留長度而接手的引擎拿不到），就在 `Stopped` 之前送一次 `Lost`，即使那一路之前送過文字也一樣。判斷只看聲音的時間範圍，不看引擎有沒有開成。引擎正常聽完而沒有字，就是沒人說話，不送 `Lost`。換語言後，舊引擎在背景 `finish`，正常返回才算聽完。已知限制：前一個舊引擎還沒收尾完又換了一次語言，前一個就當作沒聽完，停止時送 `Lost`；引擎若卡住，它的執行緒留到它自己返回為止。
- 佇列滿而某一路要 `Lost` 時，那一路已經辨識好、還在等回音判斷的句子先送出，再送 `Lost`；辨識卡住超過 2 秒才直接 `Lost`。
- 開不起來：一路失敗送 `Lost`，另一路繼續；兩路都失敗，`start` 回 `Err`。`start` 至少有一路開成功才回 `Ok`，最多等 10 秒，兩路都還沒開好也回 `Err`。`start` 途中裝置就不見的那一路算不能用：另一路能用就照常開始，那一路先送最後的話再送 `Lost`；全部都不能用才回 `Err`。
- 事件沒人收時最多留 10,000 個；還在佇列裡的先丟最舊的 `Partial`，再來才是其他（已經交到接收端的約 64 個不算）。`Lost` 與 `Stopped` 不丟；沒人收的 `Lang`、`LangFailed` 要等 `Partial` 與 `Final` 都丟完才丟最舊的。
- `Result` 是 `anyhow::Result`。
- `Event` 不加新的種類、`Call` 與 `Room` 不加欄位：已有 App 的 `match` 沒有其他分支，加了就編譯不過。新功能都用新的寫法，舊寫法的行為不變。
- 只聽對方（`Mic::Off`）：不開、不查、不列出任何麥克風，只需要 `Device::SystemSound` 的權限；沒有這個權限時 `start` 回 `Err` 並說明原因，不可改開麥克風。只開一個辨識，不送任何 `Mine` 的事件（包括 `Lost`、`Lang`），聲音也不必等另一路。
- 即時音量：
  - App 靠它判斷對方講完（安靜 0.3 秒就先問，每 50 毫秒看一次），所以每段最多 20 毫秒，裝置交出聲音到 `levels()` 拿得到，中位數 50 毫秒以內。拿到封包就算，不等另一路（那最多要等 0.5 秒）、不等辨識，`Ready` 之前也有。
  - 每一路依時間先後、不重疊；只有哪一路、時間和一個數字，不含樣本。大小是裝置原本的：麥克風裡的喇叭回音也算在內（在靜音之前量），不是數字的樣本當 0，超過 1 當 1。
  - 有些裝置安靜時不交聲音，那時沒有 `Level`。App 用 `now()` 減去最後一段大聲的 `span.end` 得出安靜多久，不可只靠收到小聲的 `Level`。
  - 沒人拿時每一路留最近 10 秒，兩路不互相擠掉；不影響事件，也不放進事件佇列。
  - 每一種 `Input` 都有；`Samples` 的 `now()` 是已播放的秒數。
- 由 App 即時餵對方的聲音（`Source::Fed`）：
  - 不收電腦的聲音，也不需要 `SystemSound` 權限；麥克風照 `mic` 用真的。`Mic::Off` 時不開任何裝置。回音過濾、文字、換語言都和 `Call` 一樣。
  - 時間：一段從上一段的結尾開始；上一段的結尾已過去超過 `LATE` 時，從現在開始，中間是靜音。`start` 之前就可以餵，從 0 秒開始。時間還沒到的不會先被聽到，也沒有 `Level`，否則文字會早於 App 播出的聲音。樣本原樣交給辨識；只有小塊（0.25 秒以內）邊產生邊餵時，音源的時鐘快一點或慢一點會逐步補正（和裝置一樣，每 10 秒看一次，前後淡接），否則回音過濾久了會對不上。
  - 餵太快：還沒到時間的加上這一段超過 `AHEAD` 秒，回 `TooFast`，整段不收、已收的不受影響，等一下可以再餵同一段。單獨一段就超過 `AHEAD` 的永遠不收，要切小。收下的不會丟。
  - 餵太慢或中斷：當作安靜，不是錯誤，不送 `Lost`；再餵就繼續。麥克風那一路照走。
  - 結束（`finish` 或丟棄 `Feeder`）：已收的照時間聽完，之後立刻是靜音，讓最後一句定稿；不送 `Lost`，整場繼續到 `stop`。
  - 停止、丟棄 `Session`、`start` 失敗或 `Fed` 沒用就丟掉之後，`push` 回 `Over`；停止時還沒到時間的不聽。
  - 麥克風不能用、中途不見或收音自己結束，只有 `Mine` 送 `Lost`，餵的那一路繼續；反過來也一樣。
- `set_lang_from_now`：新語言載入時舊語言照聽；新語言 `Ready` 後，先拿到舊語言最後的話並全部留下（還沒定稿的直接定稿），再送 `Lang`，`from` 是現在。新語言只聽那之後的聲音，中間收到的聲音不可漏。失敗照舊，送 `LangFailed`。`set_lang` 不變。
- 辨識程式當掉後不自動重開，那一路 `Lost`。要做得先定重試次數、重聽範圍、怎麼不重複，以及停止時怎麼算聽完；列為之後。
- 上面這些在 Windows 用同一套介面與同一層收音，沒有做不到的；真的在 Windows 上收音還沒驗證。沒有收音層的平台，`start` 回 `Err` 說明不支援。
- `engine::apple()`：Mac 的系統辨識（隨附的 Swift 小程式）。`engine::fake(劇本)`：測試替身。之後的 `engine::local()`：Windows。三者通過同一套 `tests/contract.rs`。
- Mac 特有的 API 只能出現在 `src/mac/`，其餘要能在 Windows 編譯；雲端測試同時在 Mac 與 Windows 編譯。

## 收音與 Mac 辨識
- 收音層 `src/capture.rs` 不碰作業系統：依時間戳排到共用時間軸、補靜音、轉成 48 kHz、校正兩支裝置的時鐘漂移（兩小時內差距小於 0.1 秒）。遲到超過 0.5 秒就當靜音，每一路最多留 10 秒。系統聲音不是 48 kHz 也要能轉。
- `Session` 的收音要留一個能注入假來源的內部入口，`Call` 與 `Room` 從收音到 `Event` 的整段接線用它測（`Sides`、音量、餵聲音在 `src/session/wiring_tests/sides.rs`）；一路 `Lost`、換裝置、停止時收音 2 秒內結束都要測到。
- `engine::apple()` 用另外的小程式 `interview-transcriber`（Swift，`build.rs` 在 macOS 編譯，放在執行檔旁邊；App 打包時要放進去並簽章）。輸入關閉時一定要自己結束，沒收過聲音也一樣，主程式當掉也不能殘留。沒有模型要回 `NoModel`，和其他失敗分開。
- `engine::apple()` 的文字要和 OpenWhy 上場版逐字相同（只正規化空白），包括它固定改的簡繁用字。用經歷卡、職缺修正術語不屬於這裡，由各 App 對 `Partial`、`Final` 的文字處理，`Engine::open` 不變。
- 已知限制：系統聲音中斷後重試的期間（最長 5 分鐘）沒有任何事件。鎖屏時 macOS 若回「沒有權限」會直接 `Lost`，尚未在真裝置確認。
- 權限與麥克風（兩個 App 開場前的檢查畫面用）：
```rust
pub enum Device { Microphone, SystemSound }
pub enum Access { Granted, Denied, NotAsked }       // 系統聲音在 Mac 分不出沒問過，回 Denied
pub fn access(device: Device) -> Access;             // 只查，絕不跳出視窗
pub fn ask(device: Device) -> Access;                // 會跳出系統視窗，只能在使用者按了按鈕之後呼叫；最多等 60 秒
pub struct Microphone { pub id: String, pub name: String, pub is_default: bool }
pub fn microphones() -> Vec<Microphone>;             // 不需要權限，也不開啟收音
```
  Windows 收電腦聲音不需權限，`access(SystemSound)` 回 `Granted`。`ask` 在 Windows 要由介面（UI）執行緒呼叫（微軟規定），只叫出詢問就馬上返回，不等答案，之後用 `access` 每秒看一兩次（在 Windows 不要在介面執行緒查，第一次尤其不可，見 `docs/windows-capture.md`）；在 Mac 則相反，會等答案，不可在介面執行緒呼叫。Windows 若說程式「沒有宣告」麥克風，等於不知道，`access` 回 `Granted`，真的能不能用由開始收音時決定。Windows 沒有 `engine::apple`；其他都能編譯。

## 範圍
`src/lib.rs`、`src/fake.rs`、`tests/contract.rs`、設定檔只由總控改；其餘屬於 `audio`。

授權：由 OpenIV（MIT OR Apache-2.0，源自 rec-rs）取出的程式保留原授權聲明。
