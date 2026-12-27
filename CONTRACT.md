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
    Samples { theirs: Vec<f32>, mine: Vec<f32>, realtime: bool }, // 測試用，48 kHz 單聲道
}
pub struct Session { /* … */ }
impl Session {
    pub fn start(input: Input, lang: Lang, engine: Arc<dyn Engine>) -> Result<Session>;
    pub fn events(&self) -> &Receiver<Event>;
    pub fn set_lang(&self, lang: Lang);           // 新語言追上了才交接；最後 10 秒內的話用新語言重聽；失敗就照舊
    pub fn stop(self) -> Vec<Event>;              // 交出剩下的事件，含 Stopped
}
pub trait Engine: Send + Sync { fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>>; }
pub trait Hearing: Send {
    fn push(&mut self, samples: &[f32]) -> Result<()>;  // 48 kHz 單聲道；跟不上時丟出錯誤，不卡住
    fn poll(&mut self) -> Vec<Heard>;                   // 不等待
    fn finish(self: Box<Self>) -> Vec<Heard>;           // 最多等 4 秒
}
pub enum Heard { Downloading, Ready, Partial(String, Span), Final(String, Span), Failed(Why) }
```
- 時間：`Heard` 的 `Span` 從那個 `Hearing` 收到的第一個樣本起算，由 `Session` 換算成共用時間軸。`Samples` 第 i 個樣本就是第 i/48000 秒；放完不會自動結束。
- 換語言：`Event::Lang` 的 `from` 是重聽的起點（不早於 10 秒前，也不切在一句話中間）。收的人把這一路 `start >= from` 的舊文字丟掉。扣掉作廢的，每一路的 `Final` 仍然依序且不重疊。還沒定稿的 `Partial` 在換手時作廢；但等滿 15 秒才交接、`from` 是現在時，舊語言還沒定稿的 `Partial` 直接當成 `Final` 送出，不能少字。兩路各自換；一路失敗時那一路照舊，另一路照換。
- 不能少字：新語言重聽的這段時間，舊語言繼續聽、繼續送。重聽範圍內有舊文字時，要等新語言的 `Partial` 或 `Final` 聽到最後一句舊文字的結尾（容許差 0.5 秒），才送 `Lang`，接著立刻送新文字；沒有舊文字就直接交接。從開始重聽起算 15 秒還沒追上（不論有沒有聽到字），就從現在交接（`from` 是現在的時間，不作廢任何文字）。追上之前就停止：不送 `Lang`，留下舊語言的文字。追上之前新語言壞掉：`LangFailed`，照舊。追上之前舊語言壞掉：等新語言接手，新的也不行才 `Lost`（這時不另送 `LangFailed`）。
- 載入逾時：`open` 之後 30 秒沒有 `Ready`、`Failed` 或 `Downloading`（每次 `Downloading` 重新計時），當作失敗；之後再要同一種語言要重新開。
- `Hearing` 要遵守：還沒收到聲音也要能給 `Ready`；`push` 要能一次吃下 10 秒的聲音；丟棄要馬上返回，慢的清理放到背景；下載中至少每 10 秒給一次 `Downloading`。都寫進 `tests/contract.rs` 裡給真引擎用的那一套檢查。
- 已知限制：換手時一句話已經講超過 10 秒還沒定稿，10 秒以前的部分不會留下。
- 送出過的 `Partial` 後來判定是回音，或定稿是空白時，送一個空字的 `Partial`，收的人把那一路還沒定稿的字清掉。定稿正常時不送。
- `set_lang` 之後每一路一定收到 `Lang`、`LangFailed` 其中一個，除非被更新的 `set_lang` 取代，或那一路已經 `Lost`、整場已停止。
- 要換的就是目前的語言（包括還沒換好就切回來）：立刻送 `Lang`，`from` 是現在的時間，不重開辨識、不作廢任何文字。被取代的 `set_lang` 不送任何事件。
- 對方有聲音時，麥克風的 `Partial` 也會等，最多 1 秒；對方安靜超過 1 秒就不等。
- 使用者真的說的話不能被當成回音刪掉：短句（6 個字以內）只有在這一場實際量到喇叭回音時（麥克風收到對方聲音的回音，或已有一句長的被認出是回音）才能只憑字面判斷；戴耳機、沒有回音時不刪。英文以整個單字比對，`no` 不等於 `know`。
- 回音：`Samples` 與 `Call` 都過濾。麥克風的句子可能比系統聲音早定稿，要等到能判斷才送出，最多多等 1 秒。樣本原樣交給辨識，可以換成靜音，不能縮放。只有量到麥克風音量跟著對方聲音起伏才能靜音；還沒量到之前（約需 3 秒對方的聲音）原樣放行，回音文字靠比對擋。已知限制：開頭這幾秒，短的回音可能漏出來。
- 關閉：兩路同時收尾。`stop` 最多 5 秒返回，`finish` 在 4 秒內給出的話都要送到；等 `finish` 的時候，麥克風已定稿、還在等回音判斷的句子照常放行，不能消失。直接丟棄時不等最後的話，2 秒內返回。卡住的 `finish` 留在背景，最晚 8 秒內清乾淨。
- 開不起來：一路失敗送 `Lost`，另一路繼續；兩路都失敗，`start` 回 `Err`。
- 事件沒人收時最多留 10,000 個；丟的是最舊的 `Partial`，再來才是其他，`Lost`、`Lang`、`LangFailed` 與 `Stopped` 不丟。
- `Result` 是 `anyhow::Result`。
- `engine::apple()`：Mac 的系統辨識（隨附的 Swift 小程式）。`engine::fake(劇本)`：測試替身。之後的 `engine::local()`：Windows。三者通過同一套 `tests/contract.rs`。
- Mac 特有的 API 只能出現在 `src/mac/`，其餘要能在 Windows 編譯；雲端測試同時在 Mac 與 Windows 編譯。

## 範圍
`src/lib.rs`、`src/fake.rs`、`tests/contract.rs`、設定檔只由總控改；其餘屬於 `audio`。

授權：由 OpenIV（MIT OR Apache-2.0，源自 rec-rs）取出的程式保留原授權聲明。
