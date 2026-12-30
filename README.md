# BarLens

BarLens 是以 Rust 開發的 Windows 11 工作列小工具，讓你不必開啟額外視窗，就能直接在工作列看到走勢圖與影片。

![工作列上的走勢圖與影片](docs/images/taskbar.png)

> **目前狀態：開發中的個人專案。** 只在一台電腦上測試過，進度見 [ROADMAP.md](ROADMAP.md)。

**[下載最新版本](https://github.com/ShowXD/bar-lens/releases/latest)**：取得 `barlens.exe` 後直接執行，不需要安裝。

## 功能

### 走勢圖

- 顯示加權指數與最多 4 檔自選的台股或 ETF 的當日走勢，紅漲綠跌。平常顯示名稱與成交價，滑鼠移到走勢圖上會換成代號與漲跌幅，滾動滾輪可切換商品。
- 真實行情需要自己的 Fugle 金鑰。沒有金鑰時只顯示標示為 `MOCK` 的模擬資料。
- 目前沒有台指期的真實行情。

### 影片與視窗預覽

- 播放動畫瘋影片：從「選擇影片」視窗選擇本季新番的最新一集，或接續帳號的觀看紀錄，或播放剪貼簿中的網址。分級確認、跳過廣告與下一集會顯示在畫面上，由你點一下才執行。
- 在工作列播放 YouTube 與 Twitch 的影片或直播：播放剪貼簿中的網址、接手瀏覽器目前的影片，或跟隨選定的瀏覽器分頁。跟隨時聲音仍由原本的瀏覽器播放。
- 也可以預覽其他視窗的即時畫面。
- 滑鼠移到影片上可暫停、靜音或放大，滾動滾輪調整音量，按右鍵關閉。放大後還可調整進度。

![放大後的影片與控制按鈕](docs/images/player.png)

### 設定

走勢圖與影片可以各自選擇螢幕，以及靠左或靠近通知區。BarLens 也可以在開機時自動啟動。

BarLens 不是看盤軟體，不提供下單功能，也不會要求交易權限。

## 使用方式

1. 從 [Releases](https://github.com/ShowXD/bar-lens/releases/latest) 下載並執行 `barlens.exe`，或自行[從原始碼建置](#從原始碼建置)。執行檔沒有數位簽章，Windows 可能顯示警告。
2. 在通知區的 BarLens 圖示上按左鍵或右鍵開啟選單。
3. 從「設定 → Fugle 金鑰」輸入金鑰，再從「設定 → 自選股票」輸入代號，例如 `2330 0050`。
4. 第一次播放影片之前，可從「設定 → 影片瀏覽器」登入 YouTube、Twitch、動畫瘋或安裝擴充功能。使用 Brave 播放動畫瘋時，請對 `ani.gamer.com.tw` 關閉 Shields，否則網站可能停在載入中。

![主選單、影片選單與設定選單](docs/images/menu.png)

工作列空間不足時，走勢圖會先縮小再隱藏，影片則會直接隱藏。

也可以從命令列播放影片：

```powershell
barlens --video <網址> [--browser brave|edge] [--mute]
```

## 選用的瀏覽器擴充功能

BarLens Desktop 是獨立的 Rust 原生應用程式，不需要瀏覽器擴充功能就能正常執行。

規劃中的 **BarLens Browser Companion** 初期支援 Chrome 與 Edge，用來提供分頁與播放狀態等資訊。目前尚未開始開發。權限與隱私要求見 [ARCHITECTURE.md](ARCHITECTURE.md#安全要求)。

## 系統需求

- Windows 11 x86-64。
- 播放影片需要 Brave 或 Edge。兩者都有時使用 Brave。

目前只在一台 build 26300 的電腦上測試過，**尚未確認支援哪些 Windows 11 版本**。

## 從原始碼建置

需要：

- Rust stable，target 為 `x86_64-pc-windows-msvc`。
- Visual Studio 或 Build Tools 的「使用 C++ 的桌面開發」工作負載，包含 MSVC x64/x86 build tools 與 Windows 11 SDK。

```powershell
cargo build --release
```

推送到 `main` 時，GitHub Actions 會建置執行檔並更新預覽版 `main-build`；推送與 `Cargo.toml` 版本相同的 `v*` 標籤時會建立正式版本。

提交變更前的檢查：

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## 行情資料

你需要自行向 [Fugle](https://developer.fugle.tw/) 申請 API 金鑰。金鑰只存放在 Windows 認證管理員，不會寫入設定檔或日誌。各方案的費用、限制與授權條款見 [ARCHITECTURE.md](ARCHITECTURE.md#行情資料來源)，內容可能變動，請以資料商公告為準。

行情資料受交易所與資料商的使用規範約束。請使用自己的金鑰，不要把取得的行情轉傳給他人。

## 隱私

- 為了跟隨影片，BarLens 會讀取瀏覽器的分頁標題與網址，但不會儲存、記錄或傳送它們。
- 只有在你按下讀取時，BarLens 才讀取動畫瘋帳號的觀看紀錄。內容只留在記憶體，關閉視窗後清除。
- 影片使用 BarLens 專用的瀏覽器設定檔，與平常使用的設定檔分開。

## 重要聲明

- Windows 11 沒有提供把第三方元件放進工作列的公開 API。BarLens 依賴未公開的工作列行為，Windows 更新後可能失效。
- BarLens 不修改系統檔案，也不使用 DLL Injection。
- 行情僅供參考，不構成投資建議。
- BarLens 是個人專案，與 Microsoft、Fugle、YouTube、Twitch、巴哈姆特動畫瘋沒有關聯。
- 影片功能供個人、非商業用途。它只顯示網頁中的播放器，各平台的條款沒有明確說明是否允許，使用前請自行確認，見 [ARCHITECTURE.md](ARCHITECTURE.md#live-preview)。BarLens 不下載影片，也不繞過內容保護或年齡驗證。

## 文件

| 文件 | 內容 |
| --- | --- |
| [ARCHITECTURE.md](ARCHITECTURE.md) | 模組、Host 抽象、狀態模型、Browser Companion、資料來源與相容性證據 |
| [DESIGN.md](DESIGN.md) | 走勢圖、主題與狀態呈現 |
| [ROADMAP.md](ROADMAP.md) | 各階段範圍、驗收標準、測試結果與目前進度 |
| [CLAUDE.md](CLAUDE.md) | 開發與 AI 代理規則 |

## 授權

BarLens 的程式碼採用 [MIT License](LICENSE)。使用的 Rust 套件各有授權，都可採用 MIT；`unicode-ident` 另含 Unicode-3.0。授權不包含行情資料與影片內容。

截圖中的行情是模擬資料。工作列截圖中的影片是 Twitch 實況，著作權屬於原作者，不在 MIT 授權範圍內；放大畫面的影片是 [Big Buck Bunny](https://peach.blender.org/)，© 2008 Blender Foundation，採用 [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/)。
