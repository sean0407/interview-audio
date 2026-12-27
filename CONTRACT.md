# 共用聲音元件：介面約定

給兩個桌面 App 用的 Rust 函式庫：收音、分辨來源、本機語音辨識。Mac 先做，Windows 之後補同一套介面。改這份要先經總控，並同時改約定測試。

## 不變的規則
1. 聲音只在記憶體，不寫檔、不上傳。沒有任何網路連線，唯一例外是作業系統自己下載語音模型。
2. 沒有呼叫 `start` 就不開麥克風、不收系統聲音。`stop` 或丟棄後 2 秒內全部關閉，系統的收音指示要消失。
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
    Lang(Speaker, Lang),                          // 這一路已換成新語言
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
    pub fn set_lang(&self, lang: Lang);           // 新語言準備好才交接；最後 10 秒內的話用新語言重聽；失敗就照舊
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
- `engine::apple()`：Mac 的系統辨識（隨附的 Swift 小程式）。`engine::fake(劇本)`：測試替身。之後的 `engine::local()`：Windows。三者通過同一套 `tests/contract.rs`。
- Mac 特有的 API 只能出現在 `src/mac/`，其餘要能在 Windows 編譯；雲端測試同時在 Mac 與 Windows 編譯。

## 範圍
`src/lib.rs`、`src/fake.rs`、`tests/contract.rs`、設定檔只由總控改；其餘屬於 `audio`。

授權：由 OpenIV（MIT OR Apache-2.0，源自 rec-rs）取出的程式保留原授權聲明。
