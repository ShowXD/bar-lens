# BarLens

BarLens 是以 Rust 開發的 Windows 11 工作列小工具平台，讓你不必開啟額外視窗、不必懸停或點擊，就能直接在工作列看到即時資訊。

> **目前狀態：Phase 1 開發中，只有專案骨架，還沒有任何小工具。** 進度見 [ROADMAP.md](ROADMAP.md)。

## 規劃中的小工具

- **Market**：在工作列顯示加權指數、櫃買指數、台股個股、ETF 與台指期（日盤、夜盤）的分時走勢圖。
- **Live Preview**：在工作列顯示你選擇的視窗的即時縮圖。影音仍由原本的應用程式播放，BarLens 不下載也不重新解碼。

BarLens 不是看盤軟體，不提供下單功能，也不會要求交易權限。

## 選用的瀏覽器擴充功能

BarLens Desktop 是獨立的 Rust 原生應用程式，不需要瀏覽器擴充功能就能正常執行。

規劃中的 **BarLens Browser Companion** 初期支援 Chrome 與 Edge，用來提供分頁與播放狀態等資訊。它會在 Live Preview 的概念驗證完成後才開始開發。權限與隱私要求見 [ARCHITECTURE.md](ARCHITECTURE.md#安全要求)。

## 系統需求

- Windows 11 x86-64。

目前只在一台 build 26300 的電腦上觀察過工作列結構，**尚未確認支援哪些 Windows 11 版本**。

## 從原始碼建置

需要：

- Rust stable，target 為 `x86_64-pc-windows-msvc`。
- Visual Studio 或 Build Tools 的「使用 C++ 的桌面開發」工作負載，包含 MSVC x64/x86 build tools 與 Windows 11 SDK。

```powershell
cargo build --release
```

## 行情資料

你需要自行向資料商申請 API Key。各方案的費用、限制與授權條款見 [ARCHITECTURE.md](ARCHITECTURE.md#行情資料來源)，內容可能變動，請以資料商公告為準。

行情資料受交易所與資料商的使用規範約束。請使用自己的金鑰，不要把取得的行情轉傳給他人。

## 重要聲明

- Windows 11 沒有提供把第三方元件放進工作列的公開 API。BarLens 依賴未公開的工作列行為，Windows 更新後可能失效。
- BarLens 不修改系統檔案，也不使用 DLL Injection。
- 行情僅供參考，不構成投資建議。

## 文件

| 文件 | 內容 |
| --- | --- |
| [ARCHITECTURE.md](ARCHITECTURE.md) | 模組、Host 抽象、狀態模型、Browser Companion、資料來源與相容性證據 |
| [DESIGN.md](DESIGN.md) | 走勢圖、顯示密度、主題與狀態呈現 |
| [ROADMAP.md](ROADMAP.md) | 各階段範圍、Phase 1 計畫、驗收標準與目前進度 |
| [CLAUDE.md](CLAUDE.md) | 開發與 AI 代理規則 |

## 授權

尚未決定，會在 Repository 公開之前確認。在那之前，本專案未授予任何使用、修改或散布的權利。
