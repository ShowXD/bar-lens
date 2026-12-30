# BarLens 架構

本文件記錄技術決定與依據。內容是設計，不代表已實作；實作進度見 [ROADMAP.md](ROADMAP.md#目前進度)。

## 證據分類

| 標示 | 意義 |
| --- | --- |
| `[文件]` | 官方文件明確記載 |
| `[實測]` | 在本專案的測試環境直接觀察到，只對該環境成立 |
| `[推論]` | 由文件、實測或第三方原始碼推導，尚未直接驗證 |
| `[未驗證]` | 假設或待查事項，不可當成設計前提 |

第三方專案的做法只能證明「有人這樣做」，因此歸為 `[推論]`。

## 測試環境

| 代號 | 環境 | 日期 |
| --- | --- | --- |
| E1 | Windows 11 Pro 26H2，build 26300.10251，三螢幕，工作列視窗的 DPI 值均為 96，圖示置中，Widgets 按鈕關閉 | 2026-12-23 |

**E1 的結果不能推廣到其他 Windows 11 版本。** 每支援一個版本，都要在該版本重新執行 [ROADMAP.md](ROADMAP.md#驗收標準) 的檢查，並在此新增一列。

## 核心架構決定

### 1. 兩種 Host，一套抽象

兩種小工具對視窗的需求不同：

- 走勢圖適合當工作列的子視窗，由工作列帶動 z-order、移動與隱藏。
- DWM Thumbnail 的來源與目的地都必須是 top-level window，否則回傳 `E_INVALIDARG`。目的地還必須屬於呼叫的程序，或是桌面視窗。`[文件]` [DwmRegisterThumbnail](https://learn.microsoft.com/en-us/windows/win32/api/dwmapi/nf-dwmapi-dwmregisterthumbnail)

這是 API 的正式契約，不是等待修正的相容性問題。因此 BarLens 從一開始就設計兩種 Host：

| | Embedded Host | Overlay Host |
| --- | --- | --- |
| 視窗 | `Shell_TrayWnd` 的子視窗 | 屬於 BarLens 的 top-level popup |
| z-order | 隨工作列 `[推論]` | 需自行維持；點擊工作列時可能被蓋住 `[推論]` |
| 自動隱藏、全螢幕 | 隨工作列隱藏 `[實測]`（全螢幕遊戲除外） | 自行偵測並隱藏，見 [Live Preview](#live-preview) |
| DWM Thumbnail | 依文件不支援 | 依文件支援 |
| 預定用途 | Market | Live Preview |

即使某個版本的子視窗碰巧能註冊 thumbnail，也不能依賴這個結果，因為它違反文件契約。

### 2. Widget 不知道自己在哪種視窗裡

Embedded Host 與 Overlay Host 共用 `WidgetHost`（`src/host.rs`）：

```rust
pub trait WidgetHost {
    /// Shows the window at `area`, which is relative to the taskbar.
    fn show(&mut self, taskbar: &Taskbar, area: Rect) -> Result<()>;
    fn hide(&self);
}
```

- 位置由 Taskbar Layout 計算，再交給 Host。兩種 Host 都收到相對於工作列的位置，Overlay Host 自行換算成螢幕座標。
- 靠左或靠右定位只影響 Taskbar Layout，Host 與 Widget 都不需要修改。見 [定位](#定位)。
- 內容不經過這個介面：Embedded Host 顯示繪製完成的畫面，Overlay Host 顯示 DWM Thumbnail。
- Widget 本身的介面尚未定案，等 Phase 3 有真正的 Widget 時再決定。`HWND`、視窗類別與 `SetParent` 都不得出現在 Widget 看得到的介面。
- 多個元件由右至左依序取得空間，影片優先，因此空間不足時先縮小、再隱藏另一個元件。

### 3. 控制視窗獨立於元件視窗

`TaskbarCreated` 只廣播給 top-level window `[文件]`（[The Taskbar](https://learn.microsoft.com/en-us/windows/win32/shell/taskbar)），而子視窗會在父視窗銷毀前先被銷毀 `[文件]`（[Window Features](https://learn.microsoft.com/en-us/windows/win32/winmsg/window-features)）。所以元件視窗無法負責自己的復原。

程式以一個隱藏的 top-level 控制視窗接收系統訊息、持有狀態，並在 Explorer 重啟後重建 Host。message-only window 收不到廣播，不能用。

### 4. BarLens Desktop 獨立運作

BarLens Desktop 是 Rust 原生應用程式。瀏覽器擴充功能是選用的附加元件，未安裝、未連線或版本不符時，Market 與 Live Preview 的既有功能都必須照常運作。設計見 [Browser Companion](#browser-companion選用)。

### 5. 五種狀態分開管理

以下狀態各自獨立更新，不得合併成單一的「狀態」列舉，也不得由其中一種直接推定另一種：

| 狀態 | 回答的問題 | 範圍 | 值（草案） |
| --- | --- | --- | --- |
| ConnectionStatus | 通訊管道是否正常？ | 每個連線：各行情 Provider、Browser Companion | 未連線、連線中、已連線、重連中 |
| MarketDataFreshness | 手上的行情有多新？ | 每個商品 | 無資料、最新、過期 |
| MarketSessionStatus | 市場現在是否交易？ | 每個商品的交易時段 | 未開盤、交易中、已收盤、休市、未知 |
| MarketProviderStatus | 供應商是否能提供服務？ | 每個行情 Provider；方案權限依商品類別判斷 | 可用、服務中斷、金鑰無效、方案不支援、超過速率限制、未知 |
| PreviewSourceStatus | Live Preview 的來源能否顯示？ | 每個預覽來源 | 未選擇、可用、已最小化、已關閉、無法預覽 |

- 是否收到 heartbeat 只影響 ConnectionStatus；是否收到行情只影響 MarketDataFreshness。已連線但沒有行情是合理的組合。
- 金鑰、方案權限、速率限制與供應商服務異常只影響 MarketProviderStatus，不寫入 ConnectionStatus。
- 判斷資料是否過期時會參考交易時段：收盤後沒有新資料不算過期。成交稀少的商品也可能長時間沒有成交，門檻待真實資料測試後決定。
- MarketSessionStatus 由交易時段模型與交易日曆決定，不由有無行情推測。日曆不可用時為「未知」。
- 只有畫面層會組合這些狀態，規則見 [DESIGN.md](DESIGN.md#狀態呈現)。
- 模擬資料是 Provider 的屬性，不是狀態。

## 模組

```text
Widget（Market、Live Preview）
        │ HostRequirement、Frame
Widget Host ── Widget Lifecycle
        │
Embedded Host / Overlay Host ── Taskbar Layout
        │
Windows Platform（唯一含 unsafe 的層）
```

| 模組 | 責任 |
| --- | --- |
| Windows Platform | 視窗、DPI、主題、工作列尋找、UI Automation、DWM 的安全封裝 |
| Taskbar Layout | 純函式：由工作列與按鈕的矩形計算可用區域，可單元測試 |
| Widget Host | 選擇、建立與重建 Host |
| Widget Lifecycle | 啟用、暫停、更新頻率、資源釋放 |
| Graphics Rendering | Direct2D 與 DirectWrite 繪圖 |
| Market Data Providers | 連線、補齊歷史、合併、重連 |
| Live Window Preview | 來源視窗的選擇、裁切與生命週期 |
| Companion Bridge（選用） | 與 Browser Companion 的 IPC、驗證與訊息檢查 |
| Configuration、Logging | 設定與日誌；日誌不得含憑證 |

這是責任劃分，不代表每項都要拆成一個 crate。目前是單一 crate，檔案對應如下。檔案之間不得循環依賴：

| 工作 | 檔案（`src/`） |
| --- | --- |
| 啟動、協調所有元件的 UI thread | `main`、`application` |
| 顯示元件的視窗 | `host`（嵌入工作列）、`overlay`（工作列前方）、`control_bar`、`preview` |
| 選單與輸入 | `menu`、`picker`、`tray`、`input`、`wheel`、`glyph` |
| 走勢圖 | `chart`（計算內容）、`render`（繪圖）、`quotes`、`sessions`、`holidays` |
| Fugle 行情 | `fugle`、`key`、`watchlist` |
| 影片 | `video`（工作執行緒）、`browser`（瀏覽器程序）、`player`、`follow`（同步）、`tabs`（讀取分頁）、`media`、`season` 與 `history`（動畫瘋的清單）、`sites`（各網站的共同介面）、`youtube`、`twitch` |
| 位置 | `taskbar`（量測）、`layout`（純計算）、`placement`（使用者的選擇） |
| Windows 共用功能 | `window`、`platform`、`automation`、`http`、`clipboard`、`autostart` |
| 監看與測試工具 | `watchdog`、`dwm_probe` |

新增行情來源時，再依實際需要抽出共用介面；目前只有 Fugle 一個來源，不預先建立抽象。

## 執行緒模型

| 執行緒 | 工作 | 限制 |
| --- | --- | --- |
| UI thread | 視窗、訊息迴圈、繪圖 | 不得阻塞 |
| UI Automation worker | 量測工作列按鈕與通知區 | 以 `COINIT_MULTITHREADED` 初始化 COM，不擁有任何視窗 |
| 休市日 worker | 下載休市日 | 只以訊息通知 UI thread |
| Fugle worker 與接收執行緒 | REST、合併；接收 WebSocket | UI thread 只讀取快照，每次更新以訊息通知 |
| 金鑰視窗 | 輸入金鑰，讀寫認證管理員 | 擁有自己的對話框，不影響 UI thread |

- 微軟建議，client 若可能與自己的 UI 互動，就在獨立的執行緒呼叫 UI Automation。該執行緒應是 MTA，而且不擁有視窗。`[文件]` [Understanding Threading Issues](https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-threading)
- UI Automation 的物件在 worker 內建立、使用與釋放，並在釋放之後才呼叫 `CoUninitialize`。只有純數值的矩形會離開該執行緒。
- 跨程序的父子視窗在技術上合法，但會隱含連結雙方執行緒的輸入佇列，後果不易掌控。[Raymond Chen](https://devblogs.microsoft.com/oldnewthing/?p=4683) 因此 BarLens 的 UI thread 卡住時，工作列也可能受影響 `[推論]`，實際程度由 Phase 1 的阻塞測試確認。

BarLens 啟動時會以 `--watch` 帶起另一個 BarLens 程序，每 0.5 秒確認 UI thread 能回應訊息，連續兩次各 1 秒沒有回應就強制結束。監看程序必須是獨立程序，不能擁有工作列的子視窗。

## 工作列整合

### 掛載順序

1. 建立視窗時帶 `WS_EX_NOACTIVATE`、`WS_EX_TOOLWINDOW`、`WS_EX_LAYERED`、`WS_EX_TRANSPARENT`。最後一項讓滑鼠穿透到工作列，避免 UI thread 卡住時連帶卡住工作列的點擊；因此 Embedded Host 的元件目前不能接收點擊。滾輪改用 Raw Input（`src/wheel.rs`）：只在游標停在元件上時以 `RIDEV_INPUTSINK` 監聽，離開就取消，因為監聽時每次移動滑鼠都會產生訊息。它只接收而不攔截，不像 `WH_MOUSE_LL` 掛鉤會在程式卡住時拖慢滑鼠；滾輪訊息仍會傳給工作列。前景是系統管理員權限的程式（例如工作管理員）時，滾輪無法切換商品；原因推測是 Windows 不把 Raw Input 傳給權限較低的 BarLens `[推論]`。這時只要游標停在元件上，就暫時移除 `WS_EX_TRANSPARENT`，直接接收 `WM_MOUSEWHEEL`；期間在元件上的點擊不會傳到工作列，UI thread 卡住時由 watchdog 處理。
2. 呼叫 `SetParent` 前先清除 `WS_POPUP` 並設定 `WS_CHILD`，因為 `SetParent` 不會自行修改這兩個樣式。`[文件]` [SetParent](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setparent)
3. 呼叫後以 `GetParent` 確認結果。原父視窗是桌面時，`SetParent` 的回傳值不能單獨用來判斷成敗 `[推論]`。

開啟開始功能表後，Windows 會把 `Shell_TrayWnd` 的視窗層級（未公開的 `GetWindowBand`）由 1 提高到 6，關閉後不一定立即恢復。這段期間 `SetParent` 回傳 `0x80070057`，直接以工作列為父視窗呼叫 `CreateWindowEx` 則回傳 `0x80070005`；已掛載的子視窗不受影響 `[實測]`（E1，2026-12-24）。因此掛載失敗後每秒重試，不改用其他方式繞過。

`Shell_TrayWnd` 這個類別名稱以及把它當父視窗的做法，都不是公開契約。TrafficMonitor 與 ComposeWindowsTaskBar 採用相同做法，表示不需要 DLL Injection 也能做到 `[推論]`。

### DPI

DPI 值與 DPI Awareness Context 是兩回事，必須分別驗證：

| | DPI 值 | DPI Awareness Context |
| --- | --- | --- |
| 意義 | 目前的縮放數值，例如 96、120、144 | 視窗如何回應縮放，例如 System、Per-Monitor V2 |
| 讀取方式 | `GetDpiForWindow` | `GetWindowDpiAwarenessContext`，再用 `AreDpiAwarenessContextsEqual` 比較 |
| 出錯時的現象 | 尺寸或位置錯誤 | 模糊，或座標被系統虛擬化 |

兩個視窗的 DPI 值相同，不代表 awareness context 相同。E1 的工作列在 96 DPI 時為 Per-Monitor V2 `[實測]`；其他縮放比例尚未測試。

父子視窗分屬不同程序且 awareness 模式不同時，`SetParent` 會強制重設子視窗程序的模式。`[文件]` [SetParent](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setparent) 所以程式會以 manifest 宣告 Per-Monitor V2，並在 `SetParent` 前後各記錄一次兩個視窗的兩種數值。記錄格式見 [ROADMAP.md](ROADMAP.md#dpi-紀錄)。

### 定位

E1 的觀察 `[實測]`：

| 項目 | 結果 |
| --- | --- |
| 主工作列 | `Shell_TrayWnd`，1920×48；有 `TrayNotifyWnd`，左緣 x=1697 |
| 主工作列空間 | 最後一個工作列按鈕右緣 x=1335，與通知區相距 362 px |
| 副工作列 | `Shell_SecondaryTrayWnd`；沒有 `TrayNotifyWnd`，但有類別為 `SystemTray.OmniButton` 的時鐘（左緣 x=1833）與隱藏的 `Start` 視窗（2026-12-24） |
| `Start` 視窗 | 存在但不可見 |
| 開始按鈕 | 兩次讀取之間位置改變，不能只量測一次 |

- 工作列按鈕沒有各自的 `HWND`，需透過 UI Automation 取得位置 `[推論]`。
- UI Automation 的類別名稱（例如 `Taskbar.TaskListButtonAutomationPeer`）未公開，可能隨版本改變。
- UI Automation 樹中，容器的類型是 `Pane`，按鈕則不是 `[實測]`。因此所有非 `Pane` 元素都視為障礙物，不認識的元素只會讓元件縮小或隱藏。
- 每秒執行 UI Automation 查詢，會讓 Explorer 的 CPU 從約 0.4% 升到 2.1% `[實測]`。所以平時只用 Win32 檢查開始按鈕與通知區，移動時或每 5 秒才查詢。
- 副工作列的右側界線取自類別以 `SystemTray.` 開頭的元素。這個名稱未公開；若改變，時鐘會被當成障礙物，影片會隱藏而不是蓋住它 `[推論]`。只查詢走勢圖與影片目前使用的工作列。
- 走勢圖可以用 `SetParent` 嵌入 `Shell_SecondaryTrayWnd` `[實測]`（build 26300.10251，E1，2026-12-28，左右兩個副螢幕）。
- 影片位置存在 `HKEY_CURRENT_USER\Software\BarLens` 的 `VideoPlace`。螢幕以 Windows 的裝置介面名稱識別，不用會重新編號的 `DISPLAY1`。
- 安全條件是「不重疊任何已知按鈕」。無法確認時就隱藏元件。

Phase 1 固定放在通知區左側。正式版本要能選擇靠左或靠右，因此從 Phase 1 起遵守：

- 位置只由 Taskbar Layout 決定，其他模組不得假設元件在右側。
- Layout 的輸入是工作列與所有已知按鈕的矩形，而不只是通知區左緣，日後才能計算左側空間。
- Phase 1 不提供定位選項，也不預留設定欄位；選項在 Phase 4 加入。

工作列圖示靠左時，左側可能沒有空間；Widgets 按鈕也可能占用左側。這些情況的處理方式在 Phase 4 決定。

### 繪圖

- Windows 8 起，子視窗支援 `WS_EX_LAYERED`。`[文件]` [Extended Window Styles](https://learn.microsoft.com/en-us/windows/win32/winmsg/extended-window-styles)
- Phase 1 用 Direct2D 畫到 32-bit 點陣圖，再以 `UpdateLayeredWindow` 顯示，不需要常駐的 swap chain。
- 使用 Direct2D 的軟體繪圖。改用後 private memory 從 36 MB 降到 6 MB `[實測]`。
- DirectComposition 也能綁定同程序的子視窗，是效能不足時的備案。`[文件]` [CreateTargetForHwnd](https://learn.microsoft.com/en-us/windows/win32/api/dcomp/nf-dcomp-idcompositiondevice-createtargetforhwnd)
- 透明效果在 E1 的工作列上呈現正確 `[實測]`。

### 自動啟動與單一執行個體

- 勾選「開機時自動啟動」時，把執行檔複製到 `%LOCALAPPDATA%\Programs\BarLens`，再登記到 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`，不需要系統管理員權限。登記的是副本，因此清理或移動開發資料夾不影響啟動。路徑加上引號，避免空格使 Windows 執行到其他程式。
- 每次啟動時，若已登記且副本與目前的執行檔不同，就在工作執行緒更新副本；最後執行的版本會成為登記的版本。取消勾選只移除登記。
- 發布版是視窗程式，不會出現主控台；輸出仍可重新導向。自動啟動時沒有輸出檔，因此不保留日誌。
- 以具名 mutex 限制同一個登入工作階段只執行一份。前一份被強制結束時，Windows 會釋放它。
- 從工作管理員停用啟動項目時，登記仍存在，選單會繼續顯示已勾選 `[推論]`。

### 安全性

2026-12-29 檢查所有會接觸外部資料的程式碼，環境為 E1：

- **重新導向**：WinHTTP 預設會跟隨重新導向，並把 `X-API-KEY` 標頭一起送到新的主機 `[實測]`。`src/http.rs` 因此停用重新導向，一律視為錯誤。
- **DLL 搜尋**：執行檔所在資料夾若有假的 `winhttp.dll`、`dwmapi.dll`、`d2d1.dll` 或 `DWrite.dll`，會先於系統檔案載入 `[實測]`。`build.rs` 因此加上連結器參數 `/DEPENDENTLOADFLAG:0x800`，只從 System32 載入，之後不再載入假的檔案 `[實測]`。
- **金鑰**：只存在 Windows 認證管理員，不寫入日誌或錯誤訊息。使用期間會留在記憶體，用完不清除；同一使用者的其他程式本來就能讀取認證，所以接受這項限制。
- **外部資料**：回應上限為 1 MB，商品代號與影片 ID 先檢查再使用。選單中的標題與名稱會跳脫 `&` 與定位字元。
- **已知限制**：伺服器若持續緩慢回傳，下載沒有總時限；只影響工作執行緒，不影響 UI thread `[推論]`。
- **依賴**：OSV 資料庫沒有列出 `Cargo.lock` 中 17 個套件的已知漏洞（查證日期 2026-12-29）。

### 圖示與選單

- `build.rs` 以 Windows SDK 的 `rc.exe` 把 `barlens.ico` 與版本資訊編入執行檔，供工作管理員、通知區與輸入視窗使用，不需要額外的依賴。
- 選單使用系統選單。圖示取自 Windows 11 內建的 Segoe Fluent Icons，開啟時依 DPI 與深淺色繪製。
- 深色選單使用 `uxtheme.dll` 序號 135（`SetPreferredAppMode`）與 136（`FlushMenuThemes`）。這兩個函式沒有公開文件，在 build 26300.10251 有效 `[實測]`（E1，2026-12-28）。找不到時選單維持淺色；如果日後序號改為其他函式，行為無法預期 `[推論]`，更新 Windows 後需要複查。
- 選擇影片視窗（`src/picker.rs`）屬於 UI thread，清單由工作執行緒讀取。使用者拖曳視窗或開啟它的系統選單時，Windows 會執行自己的訊息迴圈，BarLens 的訊息在這段期間遺失，因此結束後重新量測並更新，與選單關閉後相同。使用者拖曳後回報正常（build 26300.10251，E1，2026-12-30）。

## Live Preview

- 使用 Overlay Host 與 DWM Thumbnail。`rcSource` 可指定來源區域，`fSourceClientAreaOnly` 可只取工作區。`[文件]` [DWM_THUMBNAIL_PROPERTIES](https://learn.microsoft.com/en-us/windows/win32/api/dwmapi/ns-dwmapi-dwm_thumbnail_properties)
- 來源被遮蔽時縮圖持續更新；最小化時停在最後畫面；關閉後變黑，縮圖 handle 同時失效；來源縮放後必須重新設定 `rcSource` `[實測]`（E1，2026-12-24，本機測試視窗）。程式以 `SetWindowDisplayAffinity` 禁止擷取時，BarLens 以 `GetWindowDisplayAffinity` 偵測並移除縮圖 `[實測]`（E1，2026-12-24，本機測試視窗）；DRM 內容的畫面 `[未驗證]`，不嘗試繞過。
- 視窗預覽以 `ShowWindowAsync` 還原來源，不等待對方程式，避免卡住 UI thread。視窗以控制代碼與程序識別碼共同辨識，因為 Windows 會重複使用控制代碼。視窗標題只顯示在選擇影片視窗中，不寫入日誌。
- 瀏覽器的子母畫面視窗不會比原分頁存活更久，關閉分頁就會一起關閉 `[文件]`（[Chrome](https://developer.chrome.com/docs/web-platform/document-picture-in-picture)、[WICG](https://wicg.github.io/document-picture-in-picture/)，2026-12-24 查證）。因此只靠縮圖時，來源分頁必須保持開啟。
- 使用 YouTube 內嵌播放器 API 的做法受到限制：內嵌播放器至少 200×200 px、不得遮蓋、須以 HTTP Referer 表明身分 `[文件]`（[Required Minimum Functionality](https://developers.google.com/youtube/terms/required-minimum-functionality)，2026-12-24 查證），也不得在播放器未顯示時播放 `[文件]`（[Developer Policies](https://developers.google.com/youtube/terms/developer-policies)，2026-12-24 查證）。工作列高 48 px，放不下符合規定的播放器。
- **採用做法：螢幕外的瀏覽器視窗。** BarLens 以獨立的使用者資料夾開啟一個 Edge 應用程式視窗，移到螢幕外，再用 DWM Thumbnail 顯示。使用者自己的瀏覽器與分頁可以關閉。`[實測]`（E1，2026-12-24，本機合成影片）：
  - 預設參數：頁面變成 `hidden`，影片停止更新，縮圖全黑。
  - 加上 `--disable-features=CalculateNativeWinOcclusion --disable-backgrounding-occluded-windows --disable-renderer-backgrounding`：頁面維持 `visible`，影片約 30 fps，縮圖持續更新。沒有逐一確認哪個參數是必要的，這些參數也可能隨 Edge 版本改變。
  - 以 Brave 159.1.101.67、相同參數與全新設定檔播放一部 YouTube 公開影片（480×320、靜音、未登入）：約 40 秒內縮圖持續更新，沒有看到廣告。只測一部影片；同日使用者播放另一次時出現廣告，因此使用 Brave 不保證沒有廣告。9 個程序合計 private memory 約 709 MB，CPU 約單核心 8%；GPU 未量測。
  - 畫質不隨視窗縮小：800×640 與 500×420 都自動選 480p。在播放器選單手動選過後，YouTube 把畫質存在設定檔約一年，換影片後仍有效；一部影片的影像流量約為 480p 52 KB/s、240p 12 KB/s、144p 6 KB/s，不含聲音 `[實測]`（E1，2026-12-28，未登入的測試設定檔）。使用者已登入的專用設定檔也存下 240p。
  - `--video <網址>` 以 UI Automation 尋找 class name 含 `html5-video-player` 的元素，只顯示播放器，再置中裁成縮圖比例。這是 YouTube 網頁的內部名稱，不是公開契約；其他網站需要另外處理。
  - 啟動、尋找播放器與關閉瀏覽器都在同一個工作執行緒進行，因為每一步都可能等待數秒，在 UI thread 執行會被監看程序誤判為卡住。30 秒內找不到播放器就關閉瀏覽器，避免留下看不到也關不掉的影片。
  - 瀏覽器啟動時會搶走鍵盤焦點，使用者的輸入會進到看不見的視窗；以 `SW_SHOWNOACTIVATE` 啟動無效 `[實測]`（E1，2026-12-24，Brave）。因此啟動前以 `LockSetForegroundWindow` 鎖定前景視窗，找到播放器後解除。使用者自行切換視窗時，Windows 會自動解除鎖定 `[文件]`（[LockSetForegroundWindow](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-locksetforegroundwindow)）。
  - 瀏覽器放進 `KILL_ON_JOB_CLOSE` 的 job object，BarLens 結束或當掉時會一起關閉。
  - 使用 BarLens 專用的固定設定檔，位於 `%LOCALAPPDATA%\BarLens\barlens-video-<瀏覽器>`，保留登入、擴充元件與阻擋清單。登入資料由瀏覽器管理，BarLens 不讀取。要清除時，在設定視窗中清除，或結束 BarLens 後刪除該資料夾。
  - 選單的「設定 → 影片瀏覽器」以一般視窗開啟這個設定檔。同一個設定檔只能由一個瀏覽器使用，因此設定視窗開著時不能播放影片。以 Chromium 的 `lockfile` 判斷是否使用中 `[實測]`（E1，2026-12-24，Brave），這不是公開契約。
  - 不在使用者平常的瀏覽器中播放：同一個瀏覽器只提供一個系統媒體項目，影片視窗會取代使用者的分頁，無法跟隨 `[實測]`（E1，2026-12-24，Brave）。
  - 以系統管理員權限執行時，Chromium 會結束原本的程序（`[推論]` 自行降權重啟），因此無法使用，BarLens 會顯示訊息後結束。
  - 這種方式播放的是一般網頁，不使用內嵌播放器 API。聲音、登入、受 DRM 保護的內容、長時間播放，`[未驗證]`；服務條款見下方。廣告是否封鎖由使用者的瀏覽器決定，BarLens 不處理；也不下載影片或繞過內容保護。
- **Overlay 會被工作列蓋住。** 工作列也是置頂視窗，使用時會移到縮圖前面；開始功能表開啟期間層級更高，一般的置頂視窗無法超過 `[實測]`（E1，2026-12-24）。BarLens 每 0.5 秒把縮圖移回最前面，所以只有層級 6 期間看不到縮圖。
- **YouTube 服務條款沒有明確允許這種顯示方式。** 依據台灣地區的[服務條款](https://www.youtube.com/static?template=terms&gl=TW&hl=en)（2026-12-24 查證）：
  - 允許個人、非商業用途觀看內容，也允許以 YouTube 的內嵌播放器顯示影片 `[文件]`。
  - 除服務明確授權或事先取得書面許可外，不得存取、顯示或以其他方式使用服務的任何部分 `[文件]`。只顯示網頁中的播放器是否屬於授權範圍，條款沒有說明。
  - 不得規避、停用或干擾服務的任何部分 `[文件]`。瀏覽器封鎖廣告可能牴觸這一條 `[推論]`。BarLens 不處理廣告，但預設使用 Brave。
  - 不得以自動化方式存取服務，條文舉例為 robots、botnets、scrapers `[文件]`。以 UI Automation 尋找播放器或按下按鈕（#12）是否算在內，條款沒有說明。
  - 以上是條文整理，不是法律意見。公開發布前必須重新確認。
- **從選單播放。** 通知區圖示的選單可播放剪貼簿中的網址。只有選擇該項目時才讀取剪貼簿，而且只接受 YouTube 與 Twitch 的 HTTPS 網址；內容不寫入記錄。讀取可能要等待擁有剪貼簿的程式，因此在影片的工作執行緒進行。新影片會等舊的瀏覽器關閉後才啟動。
- **接手與跟隨瀏覽器中的影片。** 只在使用者開啟選擇影片視窗、選擇接手或跟隨期間讀取，網址與標題不寫入記錄。
  - 播放狀態、進度與控制使用系統媒體控制（[GlobalSystemMediaTransportControlsSession](https://learn.microsoft.com/en-us/uwp/api/windows.media.control.globalsystemmediatransportcontrolssession)）。它不提供網址 `[文件]`，因此另以 UI Automation 讀取網址列，再用標題比對是哪個分頁。背景分頁沒有網址列，無法讀取。
  - BarLens 的瀏覽器有自己的識別名稱，內含縮短後的設定檔資料夾名稱，可和使用者的瀏覽器區分 `[實測]`（E1，2026-12-24，Brave）。這是 Chromium 的內部格式，不是公開契約。
  - 接手：暫停原本的影片，再跳到相同進度，之後兩者無關。
  - 選擇分頁：開啟選擇影片視窗時，由工作執行緒以 UI Automation 列出瀏覽器的 YouTube 與 Twitch 分頁，完成後通知 UI thread 更新清單。以分頁的類別名稱（`Tab`、`EdgeTab`、`BraveTab`）排除網頁內的分頁元件。Brave 的 5 個分頁都有名稱與不同的 runtime ID，但沒有任何屬性包含網址，列出約需 40 ms `[實測]`（E1，2026-12-28）。類別名稱不是公開契約；Chrome 的 `Tab` `[未驗證]`。
  - 固定分頁：以 runtime ID 記住選擇的分頁。背景分頁沒有網址，因此選擇時會切換到該分頁一次。之後比對標題的變化：
    - 分頁換了影片且在前面：讀取新網址並換過去。
    - 分頁在背景換了影片：BarLens 的視窗也跳到相同標題時沿用，否則等分頁回到前面。
    - 只有 BarLens 的視窗跳到別的影片：10 秒後回到原影片，每部影片只做一次，避免反覆跳轉。
    - 分頁移到另一個視窗後 runtime ID 可能改變，此時以唯一相同的標題重新找回 `[未驗證]`。
  - Twitch 的差異 `[實測]`（E1，2026-12-29，Brave 與 Edge，未登入）：
    - 直播的分頁標題是頻道名稱，媒體標題是實況標題，因此改用媒體資訊的演出者比對。演出者是「顯示名稱 (帳號)」，兩者相同時只有名稱。錄影和 YouTube 一樣以標題比對。這不是公開契約。
    - 瀏覽目錄等其他頁面時，直播會縮到角落繼續播放，因此 BarLens 維持原本的頻道。
    - 背景分頁只有標題，無法和目錄頁區分，所以清單也會列出這類分頁，選擇後才顯示沒有影片。
    - 跟隨中的分頁換到沒有開台的頻道時不結束，等待下一個頻道；一開始就選擇這種頻道則顯示錯誤。
    - BarLens 另外播放一份直播，兩邊的延遲與廣告可能不同 `[推論]`。揪團（Raid）轉台 `[未驗證]`。
  - 直播結束後的轉址（Live Redirect）是透過自動播放進行 `[文件]` [YouTube 說明](https://support.google.com/youtube/answer/10359590)，因此兩邊可能各自轉址；實際轉址時的行為 `[未驗證]`。
  - 限制：Windows 對每個瀏覽器只提供一個系統媒體項目，因此同一個瀏覽器有多個分頁在播放時，進度與暫停只能在該項目屬於固定的分頁時同步。
  - 跟隨：每 0.5 秒比對一次，進度相差超過 2 秒才跳轉。影片長度不同時不跳轉，因為其中一邊可能正在播廣告 `[推論]`。直播沒有長度，只同步播放與暫停。登入後開啟直播可能從頭播放 `[實測]`（E1，2026-12-24，Brave，一部直播），因此載入後以 UI Automation 按一次播放器的「直播」按鈕，回到即時畫面。
  - 跟隨時 BarLens 的影片靜音。`--mute-audio` 無法在執行中解除，因此關閉原本的分頁後，以有聲音的瀏覽器從相同進度重新開啟；原本已暫停時則直接結束。不使用 Windows 的應用程式音量來靜音，因為設定可能被保留，影響使用者自己的瀏覽器 `[推論]`。
- **看不到工作列時就隱藏縮圖。** 縮圖維持置頂，不會自己跟著工作列消失。BarLens 每 0.5 秒檢查兩件事：
  - 工作列是否完整位於主螢幕內；自動隱藏時它會滑出螢幕。
  - 工作列前面是否有視窗蓋住整個主螢幕。全螢幕視窗出現時，Windows 會取消工作列的置頂並移到該視窗後面 `[實測]`（E1，2026-12-24，測試視窗）。最大化視窗不會蓋住整個螢幕。
  - 忽略隱藏、cloaked 與滑鼠穿透的視窗，因此效能顯示之類的透明疊加層不會造成誤判。
- 先用可持續更新的本機測試視窗確認 API 行為，再測試 YouTube，避免把瀏覽器的節流或內容保護誤認為 DWM 的限制。
- **Twitch 直播與錄影**（#48），以下 `[實測]` 皆為 E1，build 26300.10251，2026-12-29，Brave，未登入，各一個頻道與錄影：
  - 使用 Twitch 的彈出播放器網頁 `player.twitch.tv`，整個頁面都是影片。一般頻道頁在 800×640 的視窗中，聊天室會蓋住影片右側 `[實測]`。網址參數與元素名稱不是公開契約。
  - 有內容分級的頻道開播時短暫顯示「僅適合特定觀眾」，不需要確認即可播放。這段期間與之後，控制列都標為 `aria-hidden`，UI Automation 讀不到靜音按鈕，因此改以 `channel-player-disclosures` 元素判斷播放器已出現。調整音量前以 Tab 把焦點移進控制列，之後就能讀取；過程不按下任何按鈕 `[實測]`（2026-12-30，未登入，3 個頻道）。
  - 必須按下確認才能觀看的頻道沒有遇到，行為 `[未驗證]`。BarLens 不代替使用者確認。
  - 直播與錄影都會自動播放，沒有使用 DRM，並出現在系統媒體控制中，因此沿用相同的暫停與跳轉 `[實測]`。
  - 第一次調整音量時，把網頁的音量設為 100%（見下方「影片音量」）。音量滑桿只在控制列顯示時存在，因此短暫把焦點移到靜音按鈕，再用 UI Automation 設定。滑桿回報 0 至 100，寫入時使用 0 至 1 `[實測]`。
  - 平時讀不到音量，因此每次都從 50% 開始。
  - 頻道沒有開台時，頁面沒有播放器。15 秒內沒有開始播放就結束，並顯示原因 `[實測]`。
  - 限訂閱者的內容、登入後的行為與廣告 `[未驗證]`。BarLens 不處理廣告。
  - [服務條款](https://legal.twitch.com/en/legal/terms-of-service/)（2026-08-12 版，2026-12-29 查證）只授權個人或公司內部使用，禁止用於預期用途以外的目的，也禁止 data mining、robots 等資料蒐集方式 `[文件]`。這種顯示方式與 UI Automation 是否允許，條款沒有說明。只供個人使用，公開發布前必須重新確認。
- **動畫瘋**（#55），以下 `[實測]` 皆為 E1，build 26300.10251，2026-12-30，Brave，除另有註明外未登入：
  - 播放影片頁 `animeVideo.php`，只顯示 `video-js` 播放器的範圍。測試的集數沒有偵測到 DRM；登入後一集 23:40 從頭播到尾，沒有停頓 `[實測]`。
  - 網頁停下來等待時，以按鈕的類別或 ID 尋找，不用座標。BarLens 只在使用者點擊後按下：同意分級、跳過廣告、下一集。
  - 廣告有兩種 `[實測]`：網站自己的廣告滿 30 秒後才能跳過，不跳過也會播完並接正片；Google 的獎勵廣告會停在畫面上，倒數結束後必須關閉才會繼續。倒數結束前不提供跳過，因為提早關閉會跳出「無法獲得獎勵」的確認。
  - 播放狀態與進度來自 Windows 的媒體控制。廣告期間不顯示進度。
  - 網頁不透露音量，所以在使用者第一次調整之前，以 100% 假設；方向鍵在廣告期間會捲動網頁，因此廣告結束後才把網頁的音量設為 100%。網頁會記住靜音；以靜音開始的影片不會出現在媒體控制中，此時顯示為靜音，並在取消靜音前無法暫停或調整進度 `[推論]`。
  - Brave Shields 會擋掉廣告程式。登入的設定檔因此超過 45 秒停在「Loading」，對該網站關閉 Shields 後正常；隔離的設定檔則等約 30 秒後直接播正片 `[實測]`。60 秒內沒有開始播放就結束，並提示檢查 Shields。
  - 本季新番（#57）：讀取公開首頁 `https://ani.gamer.com.tw/` 的 HTML，不登入、不帶 Cookie，約 390 KB。啟動後 10 秒內先在工作執行緒讀取一次；作品通常更新的時段（11:50–12:30、20:25–21:00、22:55–01:30，依使用者提供的時間）每 10 分鐘讀取一次；其他時間只在開啟選擇影片視窗且資料超過 1 小時才讀取。讀取失敗且沒有清單時，每 10 分鐘重試。一天約 25 次、10 MB。結果只留在記憶體。格式沒有文件，讀不到時視窗顯示「無法取得」。`robots.txt` 沒有限制首頁，條款沒有提到讀取頁面資料 `[文件]`（2026-12-30 查證）。以 `cargo test -- --ignored reads_the_real --nocapture` 檢查格式是否仍相符。
  - 觀看紀錄（#58）：`https://ani.gamer.com.tw/viewList.php` 需要登入，因此以影片瀏覽器的設定檔在螢幕外開啟，用 UI Automation 讀取作品名稱、集數與連結，讀完就關閉瀏覽器。連結只接受動畫瘋的影片網址。未登入時網站會轉到 `user.gamer.com.tw` 的登入頁，以網頁網址判斷。`robots.txt` 不允許自動程式讀取這一頁 `[文件]`（2026-12-30 查證）；只在使用者每次按下時讀取一次，不定時、不自動讀取，使用者已知悉。內容只留在記憶體，不寫入磁碟或記錄，視窗關閉後清除。同一個設定檔只能由一個瀏覽器使用，因此播放中不能讀取；讀取中選擇影片時，先關閉讀取用的瀏覽器再播放。頁面的 class 名稱（`click-area`、`next-btn`）不是公開契約，在 build 26300.10251 以仿製的頁面驗證 `[實測]`（E1，2026-12-30）。
  - [服務條款](https://ani.gamer.com.tw/animeRule.php)（2024-06-03 版，2026-12-30 查證）限個人或家庭設備，須依動畫瘋提供的方式觀賞，免費方案不得規避廣告正常播放 `[文件]`。因此 BarLens 不自動按任何按鈕，也不處理廣告。這種顯示方式是否允許，條款沒有說明，只供個人使用。
- Windows Graphics Capture 是備案。移除擷取邊框需要使用者同意，並在 package manifest 宣告 `graphicsCaptureWithoutBorder`。`[文件]` [IsBorderRequired](https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.graphicscapturesession.isborderrequired) 未封裝的 Portable EXE 因此可能無法移除邊框 `[推論]`。
- **控制影片**（#12），以下皆為 `[實測]`（E1，build 26300.10251，2026-12-24）：
  - 播放、暫停與跳轉使用系統媒體控制。跟隨時控制使用者的瀏覽器，影片會跟著變。
  - 影片音量：使用 Windows 的應用程式音量（`ISimpleAudioVolume`），以 `IsProcessInJob` 找出屬於 BarLens 瀏覽器的工作階段。不需要鍵盤焦點，廣告期間也能使用。同時執行的 Brave 音量互不影響；但瀏覽器結束後，Windows 會把最後的音量用於下一個啟動的 Brave，不論設定檔 `[實測]`（build 26300.10251，2026-12-30，E1）。因此關閉影片前先暫停並恢復原值；原值在播放期間存於登錄檔，若 BarLens 異常結束，下一次播放影片後才會恢復。
  - 顯示的音量是 Windows 與網頁音量的乘積。每部影片第一次調整音量時，網頁的音量若不是 100%，會短暫取得鍵盤焦點來調高。
  - 解除網頁的靜音，以及把網頁的音量設為 100%，用 YouTube 的快速鍵（M、上）：以 UI Automation 讓播放器取得焦點，傳送按鍵，約 0.1 秒後把焦點還給原本的視窗。這段時間使用者的輸入會進到影片視窗。使用者已切換視窗時不歸還。
  - 選單開啟時調整音量，Windows 會因焦點移到瀏覽器而對選單的擁有者送出 `WM_CANCELMODE` 與 `WM_NCACTIVATE`，並關閉選單。前景屬於影片瀏覽器時，BarLens 不處理這兩個訊息，選單因此保持開啟。沒有焦點時，YouTube 不接受快速鍵 `[實測]`（E1，2026-12-29，Brave）。
  - 前景視窗可能是瀏覽器內的網頁子視窗，因此以最上層的視窗判斷是否需要歸還焦點 `[實測]`（E1，2026-12-29，Brave）。
  - `SetForegroundWindow` 被拒絕時仍回報成功，因此要再檢查前景視窗，失敗時改用 UI Automation 的 `SetFocus`。
  - 按下網頁按鈕（例如直播的即時按鈕）同樣會搶走焦點，因此也要歸還。
  - 以靜音開始的影片不會出現在系統媒體控制中，而 YouTube 會記住靜音，所以影片開始時先取消靜音。
  - 不採用：`--remote-debugging-pipe` 會讓網頁看到 `navigator.webdriver` 為 true，可能影響使用者的帳號；對音量滑桿設定數值無效。

## Browser Companion（選用）

BarLens Browser Companion 是瀏覽器擴充功能，使用 TypeScript 與 Manifest V3，初期支援 Chrome 與 Edge。它在 Live Preview POC（Phase 2）完成後才開始，不屬於 Phase 1。

它的目的是補足 Desktop 從視窗外部看不到的資訊，例如使用者選了哪個分頁、播放狀態，以及回到指定分頁。DWM Thumbnail 顯示的是整個瀏覽器視窗，切換分頁後畫面就會跟著改變 `[推論]`。

### 溝通架構

```text
擴充功能（service worker）
   │ Native Messaging（stdio）
Native host（瀏覽器啟動的獨立程序）
   │ 本機 IPC（預定為 named pipe）
BarLens Desktop
```

- 瀏覽器會以獨立程序啟動 native host，並以標準輸入與輸出溝通。`[文件]` [Chrome Native Messaging](https://developer.chrome.com/docs/extensions/develop/concepts/native-messaging) 所以擴充功能不能直接連到已在執行的 BarLens Desktop，需要 native host 轉送 `[推論]`。
- Native host 只做驗證與轉送，不含業務邏輯。它是獨立執行檔還是 BarLens 的另一種啟動模式，由 POC 決定。
- 單一訊息上限：native host 到瀏覽器為 1 MB，瀏覽器到 native host 為 64 MiB。`[文件]` 同上
- Content script 不能直接使用 Native Messaging，必須經由 service worker。`[文件]` 同上
- Chrome 與 Edge 各自使用不同的登錄位置註冊 native host，可以註冊在 `HKEY_CURRENT_USER`。`[文件]` [Edge Native Messaging](https://learn.microsoft.com/en-us/microsoft-edge/extensions/developer-guide/native-messaging) BarLens 只在使用者啟用此功能時寫入目前使用者的登錄，停用時移除。
- 若改用其他本機 IPC，必須先證明能滿足下方所有安全要求。

這條管道只傳遞控制命令與狀態。**影音資料的傳輸方式尚未決定，也不假設 Native Messaging 適合傳送影格**，由 POC 驗證。`tabCapture` 是候選之一，它只有在使用者操作擴充功能後才能啟動。`[文件]` [tabCapture](https://developer.chrome.com/docs/extensions/reference/api/tabCapture)

### 安全要求

#### 權限最小化

- 必要權限只有 `nativeMessaging` 與 `activeTab`；增加任何權限都要記錄理由。
- 需要持續存取網站時，使用 `optional_host_permissions`，在使用者啟用該網站時才要求。
- 不要求 `<all_urls>`、`cookies`、`history` 或 `webRequest`。
- `tabCapture` 只有在 POC 證明需要，且影音傳輸方式定案後才能加入。
- 不載入遠端程式碼。

#### IPC 身分驗證

- Native host 的 `allowed_origins` 只列出正式的擴充功能 ID；此欄位不支援萬用字元。`[文件]` [Chrome Native Messaging](https://developer.chrome.com/docs/extensions/develop/concepts/native-messaging) Native host 也要檢查瀏覽器傳入的來源參數。
- 來源參數不足以證明身分，因為其他本機程式也能自行啟動 native host 並偽造參數 `[推論]`。因此首次連線必須在 BarLens Desktop 中由使用者確認配對。
- Named pipe 必須明確設定存取權限，只允許目前的登入工作階段，並拒絕遠端連線。預設的安全描述元會給 Everyone 讀取權，不能使用。`[文件]` [Named Pipe Security](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights)
- 連線兩端都要確認對方程序的身分，並防止其他程式搶先建立同名的 pipe。
- 不使用沒有驗證的 localhost 連接埠，因為網頁與其他程式都可能連線。
- 所有訊息視為不可信任：檢查協定版本、格式、大小與允許的命令，不合規定就拒絕並中斷連線。
- 這些措施無法防禦已經以同一使用者身分執行的惡意程式，此限制必須如實說明。

#### 使用者同意

- 功能預設關閉，由使用者在 Desktop 與擴充功能兩邊各自啟用。
- 只處理使用者主動選擇的分頁，不列舉或記錄其他分頁與瀏覽紀錄。
- 傳送分頁標題或網址前先說明用途，且只傳送功能必需的欄位。這些內容不寫入日誌，也不離開本機。
- 使用中要有明顯指示，可隨時停止；解除配對後，憑證與登錄項目一併移除。

#### 內容保護

- 不繞過 DRM、內容保護或網站限制，不讀取或攔截加密媒體的金鑰。
- 不下載、不錄製，也不保存影音。
- 遇到受保護的內容時，PreviewSourceStatus 設為「無法預覽」。
- 發布前確認相關網站的服務條款，以及 Chrome 與 Edge 商店政策 `[未驗證]`。

## 行情資料流

```text
REST 歷史 K 線 ─┐
                ├─ 正規化 → 排序、去重 → 交易時段模型 → Widget
WebSocket／SSE ─┘
```

Provider 介面只輸出正規化資料，不外洩供應商的欄位名稱。共同規則：

- 先開始接收即時資料並暫存，再取歷史資料，最後合併，避免中間出現缺口。
- 每筆資料都帶商品、時段類型、時段開始日與時間。去重的鍵值依 Provider 能提供的欄位決定。
- 重連採遞增間隔並重新訂閱，接著再補一次歷史資料。
- Provider 分別回報 ConnectionStatus、MarketDataFreshness 與 MarketProviderStatus，不自行合併，見[五種狀態分開管理](#5-五種狀態分開管理)。

### 交易時段

| 商品 | 時段 | 依據 |
| --- | --- | --- |
| 台指期日盤 | 08:45–13:45；到期契約最後交易日到 13:30 | `[文件]` [臺灣期貨交易所](https://www.taifex.com.tw/cht/2/tX)，查證日期 2026-12-23 |
| 台指期夜盤 | 15:00–次日 05:00；到期契約最後交易日無夜盤 | 同上 |
| 上市、上櫃現貨與指數 | 09:00–13:30，13:25 起為收盤集合競價 | `[文件]` [證交所](https://www.twse.com.tw/zh/products/system/trading.html)，查證日期 2026-12-24；上櫃未另外查證 |
| 休市日 | 證交所 OpenAPI `holidaySchedule`，不需金鑰。當時只回傳 2027 年，且包含「開始交易日」等有交易的日子 | `[實測]` [API](https://openapi.twse.com.tw/v1/holidaySchedule/holidaySchedule)，2026-12-24 |

- 長假前最後交易日仍有夜盤，到次日 05:00。根據新聞報導與期交所公文的搜尋摘要，2026-12-24。
- 夜盤的參考價原則上是當日日盤的每日結算價，次一日盤沿用同一個值 `[文件]` [期交所](https://www.taifex.com.tw/cht/4/aHIntroduction)，查證日期 2026-12-24。
- 時段模型（`src/sessions.rs`）只依時鐘與休市日計算。沒有該年度的休市日時，平日一律為「未知」。
- 休市日（`src/holidays.rs`）在工作執行緒下載，成功後每 24 小時更新，失敗時 10 分鐘後重試。依年度存在 `HKCU\Software\BarLens` 的 `Holidays<年度>`，因此新年度不會覆蓋今年。內容有任何不符預期之處就整份捨棄，沿用已保存的資料。
- 台指期與現貨共用同一份休市日。2026 與 2027 年的期交所行事曆中，平日的非交易日與證交所相同 `[文件]` [期交所](https://www.taifex.com.tw/cht/4/calendar)，查證日期 2026-12-24。其他年度未比對。
- 臨時停市（例如颱風）不一定會列入休市日，這時仍會顯示為交易日。

夜盤跨越午夜，所以不能以日曆日期分組。Fugle 的日內行情以夜盤開盤當天為日期，歷史行情則使用不同的日期 `[文件]`，合併時必須轉換。

## 行情資料來源

**查證日期：2026-12-23。** 費用、限制與條款隨時可能變動，實作與發布前都要重新查證，並更新日期。

### Fugle

| 項目 | 內容（查證日期 2026-12-23） |
| --- | --- |
| 基本用戶 | 免費；台股 WebSocket 5 訂閱、1 連線；台股日內行情 60 次／分鐘；不含期權行情 |
| 開發者 | $1,499／月或 $14,990／年；台股與期權 WebSocket 各 300 訂閱、2 連線；日內行情各 600 次／分鐘 |
| 進階用戶 | $2,999／月或 $29,990／年；台股與期權 WebSocket 各 2,000 訂閱、3 連線；日內行情各 2,000 次／分鐘 |
| 期權歷史行情 | 基本用戶不含；開發者 60 次／分鐘，標示「體驗至 2026/12/31」，之後是否保留 `[未驗證]`；進階用戶 60 次／分鐘 |
| 指數代碼 | 加權指數 `IX0001`、櫃買指數 `IX0043` |
| 台指期近月 | 別名 `TXF1!`。最後交易日當天仍指向到期合約，次一交易日才切換 |
| 夜盤 | REST 使用 `session=afterhours`，WebSocket 使用 `afterHours` |
| 連線維持 | 伺服器每 30 秒送出 heartbeat |
| 帳號 | 每位使用者限用一個帳號，不得規避使用限制 |
| 資料授權 | 需遵守證交所、期交所與櫃買中心的交易資訊使用管理辦法；不得轉接、出售、出租、轉讓、再授權或傳送予第三人 |

來源：[方案及價格](https://developer.fugle.tw/docs/pricing)、[使用規範與聲明](https://developer.fugle.tw/docs/data/intro)、[完整 API 文件](https://developer.fugle.tw/llms-full.txt)。

因此，**台指期功能不能使用 Fugle 免費方案。** 期貨的 `intraday/ticker` 另有 `referencePrice` 欄位，可依日盤或夜盤查詢；指數沒有這個欄位，以 `previousClose` 取代 `[文件]`（查證日期 2026-12-24）。

Provider（`src/fugle.rs`）的做法：

- 一條連線同時訂閱加權指數與最多 4 檔自選股票的 `candles` 頻道，用滿免費方案的 5 個訂閱，切換商品不需重新訂閱。歷史 K 線用 REST 的 `candles` 取得，名稱與參考價用 `ticker` 取得。更改自選股票時重新連線。
- 先查 `ticker` 再訂閱。股票的 `ticker` 回報 404 時視為沒有這個代號，不訂閱，避免錯誤代號中斷其他商品 `[推論]`；下次連線會重新查詢。
- 股票的參考價使用 `referencePrice`，沒有時才用 `previousClose`；指數只有 `previousClose`。參考價只在日期與顯示的時段相同時使用。
- 重連間隔由 5 秒倍增到 300 秒，超過速率或連線數限制時至少 60 秒。金鑰無效或方案不支援時不重試，等使用者更換金鑰。
- 加權指數的最後一根 K 線開始後超過 150 秒，就視為過期；收盤後則與收盤時間比較。這個門檻是推論 `[推論]`。股票可能好幾分鐘沒有成交，因此只在連線中斷時視為過期。
- 75 秒沒有任何訊息就重連。WinHTTP 的接收逾時選項對 WebSocket 無效 `[實測]`（build 26300.10251，2026-12-28），所以由程式計算。
- 金鑰存在 Windows 認證管理員的 `BarLens/Fugle`，只放進 WebSocket 驗證訊息與 `X-API-KEY` 標頭。

### Shioaji

| 項目 | 內容（查證日期 2026-12-23） |
| --- | --- |
| 連線方式 | 使用者需另外執行 `shioaji server start`，由本機 server 提供 HTTP API 與 SSE |
| 訂閱與連線 | 最多 200 個訂閱；每個 `person_id` 最多 5 個連線；每日登入最多 1,000 次 |
| 流量 | 每日 500 MB 起，依交易量提高；訂閱推送不計入流量 |
| 台指期 | 必須先查出 `target_code`。漏帶時伺服器仍回 200，但只會送出 heartbeat |
| 重連 | SSE 重連後需重新訂閱 |
| 開戶條件 | 需要永豐金帳戶，分別簽署證券與期貨文件，並在模擬環境完成測試 `[文件]` [服務條款](https://sinotrade.github.io/zh/tutor/prepare/terms/)，查證日期 2026-12-24 |
| 費用與資料授權 | `[未驗證]` |

來源：[使用限制](https://sinotrade.github.io/tutor/limit/)、[期貨串流](https://sinotrade.github.io/tutor/market_data/streaming/futures/)。

`target_code` 的錯誤不會回報。交易時段內持續「已連線但沒有行情」時，Provider 必須檢查訂閱內容並記錄警告；非交易時段則屬正常。

### 授權對設計的影響

- 每位使用者使用自己的金鑰，在自己的電腦連線。BarLens 不架設轉接伺服器。
- 測試資料一律合成，不提交真實行情。
- BarLens 公開發布是否需要額外授權 `[未驗證]`，Phase 5 前必須向資料商確認。

## 相容性結論總表

| 項目 | 狀態 |
| --- | --- |
| 子視窗可使用 `WS_EX_LAYERED` | `[文件]` |
| DWM Thumbnail 不支援子視窗目的地 | `[文件]`、`[實測]` 只限 E1 |
| `TaskbarCreated` 只送給 top-level window | `[文件]` |
| 工作列結構與尺寸 | `[實測]` 只限 E1 |
| 不用 DLL Injection 即可嵌入 | `[實測]` 只限 E1 |
| 自動隱藏、全螢幕時隨工作列隱藏 | `[實測]` 只限 E1；全螢幕遊戲尚未測試 |
| UI thread 卡住時，點過元件之後，工作列的點擊會延遲；滑鼠穿透的元件不會 | `[實測]` 只限 E1，每種情況只測一至兩次 |
| Native host 由瀏覽器以獨立程序啟動 | `[文件]` |
| Browser Companion 的影音傳輸方式 | `[未驗證]` |
| 工作列的 DPI Awareness Context | `[實測]` 只限 E1、96 DPI |
| E1 以外的 Windows 11 版本 | `[未驗證]` |

## 參考專案

只參考做法，不複製程式碼。

- [TrafficMonitor](https://github.com/zhongyang219/TrafficMonitor)：Anti 996 License。
- [ComposeWindowsTaskBar](https://github.com/LionZXY/ComposeWindowsTaskBar)：README 標示 Apache-2.0。
