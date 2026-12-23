# BarLens 專案規則

BarLens 是 Windows 11 工作列小工具平台，使用 Rust。開始工作前先讀 [ROADMAP.md](ROADMAP.md) 的「目前進度」，它同時是本專案的進度文件，不要另建 `docs/PROJECT_STATUS.md`。

## 文件分工

同一項資訊只寫在一處，其他文件用連結引用。

- [ARCHITECTURE.md](ARCHITECTURE.md)：技術決定、證據、行情來源的費用與條款。
- [DESIGN.md](DESIGN.md)：畫面與互動。
- [ROADMAP.md](ROADMAP.md)：範圍、驗收標準、進度與測試結果。

## 證據標示

對 Windows 行為或外部 API 下結論時，必須標示證據類型，定義見 [ARCHITECTURE.md](ARCHITECTURE.md#證據分類)。

- 實測結果要寫明 Windows build、日期與環境，不能推廣到沒測過的版本。
- 行情 API 的費用、限制與授權條款必須附上來源與查證日期。
- 不要虛構 API 規格、代碼或行情。查不到就標 `[未驗證]`。

## 架構限制

- Widget 不得接觸 `HWND`、工作列視窗類別或 `SetParent`，只能透過 Host 抽象運作。
- `unsafe` 與 Win32 呼叫只能出現在平台層，每個 `unsafe` 區塊都要有 `// SAFETY:` 註解。
- 視窗、GDI、COM、DWM thumbnail 等資源一律用 RAII 釋放。
- UI thread 不得執行網路、檔案 I/O、UI Automation 或任何可能阻塞的呼叫。跨程序父子視窗會連結雙方的輸入佇列，卡住時可能連帶影響工作列。
- UI Automation 只能在專用的 MTA 工作執行緒執行，該執行緒不得擁有視窗。
- 取不到可靠的工作列位置時就隱藏元件，不要猜測位置。
- 位置只由 Taskbar Layout 決定，其他模組不得假設元件靠左或靠右。
- ConnectionStatus、MarketDataFreshness、MarketSessionStatus、MarketProviderStatus 與 PreviewSourceStatus 分開管理，不得合併或互相推定。定義見 [ARCHITECTURE.md](ARCHITECTURE.md#5-五種狀態分開管理)。
- 不使用 DLL Injection，不修改系統檔案。

## Browser Companion

- 它是選用元件。BarLens Desktop 不得依賴它才能啟動或提供既有功能。
- Phase 2 完成並確認之前，不要建立相關程式碼或依賴。
- 使用 TypeScript 與 Manifest V3。增加任何擴充功能權限前，先在 [ARCHITECTURE.md](ARCHITECTURE.md#安全要求) 記錄理由並取得同意。
- 來自擴充功能或 native host 的訊息一律視為不可信任。
- 不繞過 DRM 或內容保護，不記錄瀏覽紀錄、網址或分頁標題。

## 公開 Repository 之前

- 必須先確認開源授權並加入授權檔。授權未定時，不得將 Repository 設為公開。

## 依賴

每個階段只加入當下需要的依賴。Phase 1 的 runtime 依賴只有 `windows` crate。

## 行情與憑證

- API Key 不得出現在原始碼、設定範例、日誌、測試資料或文件中。
- 測試資料必須是合成的。不要把真實行情錄下來提交，這可能違反交易所與資料商的轉傳限制。
- 不實作下單，也不要求交易權限。

## 檢查指令

Phase 1 建立 Cargo 專案後適用：

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## 會影響桌面的測試

- 重新啟動 Explorer、變更縮放或主題之前，先告知使用者。
- 刻意阻塞 UI thread 的測試，優先在虛擬機或隔離環境執行，而且必須先啟動外部的逾時與恢復機制。流程見 [ROADMAP.md](ROADMAP.md#阻塞測試)。
