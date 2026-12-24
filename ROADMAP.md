# BarLens 路線圖

## 目前進度

更新日期：2026-12-24

- **目標**：完成 Phase 1。目前分支為 `feature/embedded-host`（#2）。
- **已完成**：可行性查證；五份規劃文件已通過審查。Phase 1 計畫原則上已同意。
- **已完成並合併**：Rust 專案骨架與 CI（#1）。
- **進行中**：工作列測試元件（#2）。掛載、定位、繪圖與程式結束已在 E1 驗證，結果見[測試結果](#測試結果)。主題切換、Explorer 重啟、5 分鐘閒置、縮放、自動隱藏與工作列點擊也已通過。全螢幕只用測試視窗驗證過；實際影片與遊戲目前無法測試，由使用者決定延後，驗收項目維持未完成。
  - **已知限制**：開始功能表開啟後，工作列暫時不接受新的子視窗，BarLens 會每秒重試，見 [ARCHITECTURE.md](ARCHITECTURE.md#掛載順序)。已掛載的元件不受影響。
- **尚未開始**：DWM Thumbnail 測試（#3）。
- **已確認的決定**：
  - Market 使用 Embedded Host，Live Preview 使用 Overlay Host，兩者共用 Host 抽象。
  - Phase 1 放在通知區左側；正式版本保留靠左與靠右的能力。
  - Phase 1 提早測試 DWM Thumbnail。
  - Browser Companion 是選用元件，在 Phase 2 之後開始。
  - 五種狀態分開管理。
  - Repository 公開之前必須確認開源授權。
- **建置環境**：已通過[開工條件](#開工條件)，2026-12-23 驗證：
  - Rust 1.100.1（`x86_64-pc-windows-msvc`）、MSVC 14.44.35207、Windows SDK 10.0.26100.0。
  - 最小的 Rust 程式，以及呼叫 `user32` 與 `dwmapi` 的程式，都能編譯並執行。
- **遠端 Repository**：`ShowXD/bar-lens` 已建立且未公開，`origin` 與 `main` 的上游已設定並驗證可用。
- **待決定**：使用者希望影片以類似 YouTube 子母畫面的方式顯示，且不需要維持分頁開啟。螢幕外瀏覽器視窗的做法已用本機影片（Edge）與一部 YouTube 影片（Brave）驗證可行，見 [ARCHITECTURE.md](ARCHITECTURE.md#live-preview)；待使用者確認後納入 #3。
- **下一步**：確認影片的做法；安排阻塞測試與全螢幕確認，完成 #2 其餘的[驗收標準](#驗收標準)。重啟 Explorer、變更縮放與主題前需先告知使用者。

## 階段總覽

| 階段 | 範圍 | 完成條件 |
| --- | --- | --- |
| 1. Windows 整合 POC | 在主螢幕工作列顯示測試元件 | 通過下方的 Phase 1 驗收 |
| 2. Live Preview POC | Overlay Host、選擇視窗、裁切、共同 Host 介面 | 來源被遮蔽、最小化、關閉時行為明確；能與 Embedded Host 並存；資源正確釋放 |
| 3. Market Widget | 先用 Mock Provider，再接真實行情與台指期日夜盤 | 時段、參考價、顏色、合併、重連與狀態分離都有自動測試；真實資料與資料商畫面比對一致 |
| 4. Widget 管理 | 新增、移除、排序、靠左與靠右定位、設定、開機啟動、多螢幕 | 設定重啟後保留；兩種定位都不重疊按鈕；不同 DPI 的螢幕都能正確顯示 |
| 5. 發布 | 效能評估、Portable EXE、GitHub Releases | 完成支援版本清單；確認行情授權；資源用量符合目標 |

每個階段完成並確認後，才開始下一個。

### 選用項目：Browser Companion

- **開始條件**：Phase 2 完成並確認，再另行核准。它不屬於 Phase 1，也不是 Phase 3 至 5 的前提。
- **POC 範圍**：
  - Chrome 與 Edge 的 Manifest V3 擴充功能，使用 TypeScript。
  - 以 Native Messaging 與 BarLens Desktop 交換控制命令與狀態。
  - 比較影音資料的傳輸方式，再決定是否採用。
- **完成條件**：
  - 未安裝、斷線或版本不符時，BarLens Desktop 的既有功能不受影響。
  - 未配對、來源不符、格式錯誤或過大的訊息都會被拒絕，且有自動測試。
  - 實際權限符合 [ARCHITECTURE.md](ARCHITECTURE.md#安全要求) 的清單，解除配對後沒有殘留的登錄項目。
  - 受保護的內容顯示為無法預覽。
  - 影音傳輸方式有實測依據；若沒有合適的方式，就只保留控制與狀態功能。

### 公開 Repository 的條件

這項檢查與發布階段無關，只要準備將 Repository 設為公開就必須先完成：

- [ ] 確認開源授權，加入 `LICENSE`，並更新 [README.md](README.md#授權)。
- [ ] 確認依賴與參考專案的授權相容，而且沒有複製第三方程式碼。
- [ ] 確認版本歷史中沒有憑證、個人資料或真實行情。

## Phase 1：Windows 整合 POC

### 開工條件

全部通過後，才建立 issue 與開發分支：

- [x] Rust：`rustc` 與 `cargo` 可執行，target 為 `x86_64-pc-windows-msvc`。
- [x] MSVC Linker：能編譯並執行最小的 Rust 程式。
- [x] Windows SDK：能編譯並執行呼叫 Win32 API 的最小程式。

### 範圍

包含：

- 只在主螢幕，以 Embedded Host 顯示固定的測試圖案。
- 定位、DPI、主題、Explorer 重啟、全螢幕與資源用量。
- 獨立的 DWM Thumbnail 測試模式。
- 基本 CI。

不包含：行情、設定檔、定位選項、點擊互動、副螢幕、開機啟動、完整的 Overlay Host、Browser Companion。

### 預計檔案

| 檔案 | 用途 |
| --- | --- |
| `Cargo.toml`、`Cargo.lock`、`.gitignore` | 專案設定；runtime 依賴只有 `windows` |
| `build.rs`、`app.manifest` | 嵌入 Per-Monitor V2 與 Windows 相容性宣告 |
| `src/main.rs` | 啟動與參數 |
| `src/host.rs` | 控制視窗、訊息迴圈、Embedded Host |
| `src/platform.rs` | DPI awareness 與系統主題 |
| `src/taskbar.rs` | 工作列尋找、UI Automation worker |
| `src/layout.rs` | 位置計算純函式與單元測試 |
| `src/render.rs` | 測試圖案 |
| `src/dwm_probe.rs` | DWM 測試模式與本機測試視窗 |
| `tests/manifest.rs` | 確認 manifest 已嵌入且生效 |
| `.github/workflows/ci.yml` | fmt、clippy、test |

### 實作順序

1. 建立專案、manifest 與 CI。
2. 建立隱藏的 top-level 控制視窗。
3. 掛載元件視窗，並記錄 `SetParent` 前後的 DPI 狀態。
4. 在獨立的 MTA 執行緒量測位置：每秒以 Win32 檢查開始按鈕與通知區是否移動，移動時或每 5 秒才以 UI Automation 查詢；有變化才通知 UI thread。
5. 繪製測試圖案，只在尺寸、DPI 或主題改變時重畫。
6. 處理主題變更與 Explorer 重啟。
7. 執行 DWM 測試。
8. 執行驗收並記錄結果。

設計理由見 [ARCHITECTURE.md](ARCHITECTURE.md#核心架構決定)。

### 技術風險

| 風險 | 處理方式 |
| --- | --- |
| 工作列結構隨 Windows 更新改變 | 相關程式集中在平台層；找不到時隱藏並記錄 |
| UI thread 卡住時拖累工作列 | UI thread 不執行可能阻塞的工作；以隔離環境測試影響 |
| UI Automation 類別名稱改變或呼叫過慢 | 在獨立 worker 執行；資料不完整時隱藏元件 |
| awareness context 不一致造成模糊或座標錯誤 | manifest 宣告 Per-Monitor V2；掛載前後都記錄 |
| 圖示太多，空間不足 | 依顯示密度縮小，再不足就隱藏；以單元測試涵蓋 |
| 透明效果在工作列上不正確 | 改評估 DirectComposition |

### 驗證方法

#### DPI 紀錄

每次掛載都記錄下表。DPI 值與 awareness context 分開判定，不能用其中一項推論另一項。

| 時間點 | 對象 | DPI 值 | Awareness Context |
| --- | --- | --- | --- |
| `SetParent` 前 | 元件視窗 | | |
| `SetParent` 前 | `Shell_TrayWnd` | | |
| `SetParent` 後 | 元件視窗 | | |
| `SetParent` 後 | `Shell_TrayWnd` | | |
| 變更縮放後 | 元件視窗 | | |
| 變更縮放後 | `Shell_TrayWnd` | | |

也要記錄 BarLens 程序本身的 awareness 是否在 `SetParent` 後被重設。

#### DWM 測試

1. **本機測試視窗**：由 BarLens 開啟一般的 top-level 視窗，持續更新遞增的影格編號與移動圖形。
2. 對三種目的地各註冊一次，記錄 HRESULT、是否有畫面，以及影格編號是否持續更新：
   - 工作列的子視窗：預期 `E_INVALIDARG`。
   - 以工作列為 owner 的 popup。
   - 置頂 popup。
3. 對成功的目的地，測試來源被遮蔽、最小化、縮放與關閉，並確認 `rcSource` 裁切正確。
4. **上述行為都明確後才測試 YouTube。** 如果只有 YouTube 失敗，問題應從瀏覽器或內容保護查起，不要歸因於 DWM。

即使子視窗意外成功，也不改變使用 Overlay Host 的決定。

#### 阻塞測試

這項測試可能讓工作列失去回應。

- **環境**：優先使用有還原點的 Windows 11 虛擬機。沒有虛擬機時先延後，要在實體機執行必須另外取得同意，並先儲存所有工作。
- **外部監看程式**：由獨立的程序啟動 BarLens 並計時，不依賴 BarLens 自己恢復。
- **流程**：
  1. 監看程式先啟動，並確認 Explorer 正常。
  2. BarLens 讓 UI thread 阻塞 5 秒，期間由監看程式記錄工作列是否有回應。
  3. 開始後 15 秒，不論結果都強制結束 BarLens。
  4. 再過 10 秒工作列仍無回應時，重新啟動 Explorer。
  5. 仍無法恢復時，還原虛擬機。
- **紀錄**：工作列無回應的時間、是否需要重啟 Explorer、環境與 build。
- 虛擬機的 build 可能與實體機不同，結果只適用於測試的 build。

### 驗收標準

自動檢查：

- [x] `cargo fmt --check`
- [x] `cargo clippy --all-targets -- -D warnings`
- [x] `cargo test`

必須通過：

- [x] 元件顯示在通知區左側，不重疊任何按鈕；開關多個程式後 2 秒內修正位置。
- [x] 100%、125%、150% 縮放下，位置正確且文字清晰。
- [x] DPI 紀錄表已填完，掛載後元件仍是 Per-Monitor V2。
- [x] 切換深色與淺色主題後 2 秒內更新。
- [x] Explorer 重啟三次，每次都在 5 秒內恢復，沒有重複的元件。
- [ ] 全螢幕影片、全螢幕遊戲與自動隱藏時，元件隨工作列隱藏並正確恢復。
- [x] 開始功能表、工作列按鈕與通知區都能正常點擊。
- [x] 強制結束 BarLens 後，工作列沒有殘留或異常。
- [x] 閒置 5 分鐘：平均 CPU 低於單核心 0.5%，private memory 低於 30 MB，GPU 接近 0%。

資源數字是暫定目標，尚無實測依據，可依結果調整。

必須有結果，但不要求特定結論：

- [ ] 三種 DWM 目的地在本機測試視窗的結果。
- [ ] YouTube 的 DWM 結果。
- [ ] 阻塞測試；若因沒有隔離環境而延後，需註明原因，並在 Phase 2 開始前完成。

以上結果只適用於測試的 Windows build。若 Embedded Host 無法通過，就停止並重新評估，不直接進入 Phase 2。

### 測試結果

E1 的定義見 [ARCHITECTURE.md](ARCHITECTURE.md#測試環境)。

| 日期 | Windows build | 環境 | 項目 | 結果 |
| --- | --- | --- | --- | --- |
| 2026-12-23 | 26300.10251 | E1 | 掛載與顯示 | 通過。透明背景正確，沒有重疊按鈕 |
| 2026-12-23 | 26300.10251 | E1 | DPI（96） | `SetParent` 前後，元件與 `Shell_TrayWnd` 都是 96、Per-Monitor V2；UI thread 也維持 Per-Monitor V2 |
| 2026-12-23 | 26300.10251 | E1 | 重新定位 | 通過。新增 8 個按鈕後由 200 px 縮為 192 px；移除後約 1 秒恢復 |
| 2026-12-23 | 26300.10251 | E1 | 開關開始功能表 | 元件維持顯示 |
| 2026-12-23 | 26300.10251 | E1 | 結束程式 | `WM_CLOSE` 正常結束；強制結束後沒有殘留 |
| 2026-12-23 | 26300.10251 | E1 | 資源（release，30 秒，非正式驗收） | CPU 0.21%、private memory 6 MB；Explorer CPU 0.65% → 0.68% |
| 2026-12-24 | 26300.10251 | E1 | 主題切換 | 通過。深色→淺色→深色，兩次都在 1.8 秒內的截圖中確認已更新 |
| 2026-12-24 | 26300.10251 | E1 | Explorer 重啟三次（重試修正前，BarLens 以系統管理員權限執行） | 4.9、4.2、4.2 秒恢復，每次都只有一個元件，位置正確。沒有收到 `TaskbarCreated`，靠定期查詢恢復 |
| 2026-12-24 | 26300.10251 | E1 | Explorer 重啟三次（量測失敗後 1 秒重試，BarLens 以一般權限執行） | 通過。3.6、3.2、3.3 秒恢復，每次都只有一個元件，位置正確，且都收到 `TaskbarCreated` |
| 2026-12-24 | 26300.10251 | E1 | 閒置（release，321 秒） | 通過。CPU 0.2%、private memory 最高 6 MB、GPU 0% |
| 2026-12-24 | 26300.10251 | E1 | 縮放 125% | 通過。執行中由 100% 變更後 2.9 秒就位，重新啟動也正確；寬 193 px，沒有重疊，文字清晰 |
| 2026-12-24 | 26300.10251 | E1 | 縮放 150% | **部分完成**。按鈕與通知區之間約剩 65 px，低於最小寬度 144 px，元件正確隱藏；尚未看到 150% 的顯示效果。恢復 100% 後 2.4 秒重新顯示 |
| 2026-12-24 | 26300.10251 | E1 | DPI（變更縮放後） | 元件與 `Shell_TrayWnd` 同為 120（125%）、144（150%），都是 Per-Monitor V2。在 125% 下掛載，`SetParent` 前後都是 120、Per-Monitor V2，UI thread 也維持 Per-Monitor V2；150% 下沒有掛載，因此沒有紀錄 |
| 2026-12-24 | 26300.10251 | E1 | 自動隱藏 | 通過。元件隨工作列隱藏，游標移到螢幕底部時一起出現，重複兩次皆正確；關閉自動隱藏後恢復 |
| 2026-12-24 | 26300.10251 | E1 | 全螢幕（無邊框、非置頂的測試視窗） | 元件與工作列都被蓋住，關閉視窗後恢復。**尚未測試實際的全螢幕影片與遊戲** |
| 2026-12-24 | 26300.10251 | E1 | 縮放 150%（第二次） | 工作列圖示仍太多，元件正確隱藏，還是沒看到 150% 的顯示效果 |
| 2026-12-24 | 26300.10251 | E1 | 縮放 150%（第三次，圖示暫時靠左） | 修正前：空間足夠仍隱藏，原因是通知區第一個按鈕回報 1586，比通知區左緣 1587 少 1 px。修正後通過：變更後 1.6 秒就位，重新啟動也正確，寬 300 px，文字清晰；`SetParent` 前後都是 144、Per-Monitor V2。前兩次的隱藏也受此誤判影響 |
| 2026-12-24 | 26300.10251 | E1 | 實際點擊 | 通過。開始按鈕、檔案總管按鈕與通知區展開箭頭都能開啟與關閉，元件維持顯示 |
| 2026-12-24 | 26300.10251 | E1 | 開始功能表開啟後掛載 | 通過，每秒重試有效。沒有 BarLens 時，工作列同樣會由層級 1 升為 6，是 Windows 的行為。層級 6 時啟動 BarLens，掛載被拒絕 2 次；切換視窗後 1.3 秒層級恢復，元件隨即出現，共 2.2 秒（一次） |
| 2026-12-24 | 26300.10251 | E1 | 層級 6 的持續時間 | 不固定：約 2 秒，也曾超過 4 分鐘後以重啟 Explorer 恢復。恢復條件未確認，期間新啟動的 BarLens 不會顯示 |

已知限制：工作列圖示靠左時，開始按鈕不會移動，新增按鈕後最久約 5 秒才會重新定位，**不符合 2 秒的標準**。上述結果只涵蓋圖示置中。

以系統管理員權限執行時收不到 `TaskbarCreated` `[實測]`，可能是 UIPI 阻擋了一般權限的 Explorer 送來的訊息 `[推論]`。此時仍會靠定期查詢恢復。

## 待查事項

| 事項 | 期限 |
| --- | --- |
| 圖示靠左時，如何以低成本在 2 秒內偵測按鈕變動 | Phase 4 前 |
| 工作列視窗層級由 6 恢復為 1 的條件 | Phase 2 前 |
| 工作列在層級 6 時，是否會蓋住 Overlay Host | #3 |
| 其他 Windows 11 版本的行為 | Phase 5 前 |
| 現貨交易時段與休市日的正式來源 | Phase 3 前 |
| 台指期日盤與夜盤應使用的參考價欄位 | Phase 3 前 |
| Shioaji 的費用、開戶條件與資料授權 | Phase 3 前 |
| 重新查證所有行情 API 的費用、限制與條款 | Phase 3 開始前與 Phase 5 發布前 |
| BarLens 的開源授權 | 公開 Repository 前 |
| Browser Companion 的影音傳輸方式 | Browser Companion POC |
| 瀏覽器商店政策與網站服務條款 | Browser Companion 發布前 |
| 靠左定位在圖示靠左或顯示 Widgets 時的處理 | Phase 4 前 |
| 公開發布是否需要額外的行情授權 | Phase 5 前 |
