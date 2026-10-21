# `legacy/` — 已确认无引用的死文件

> **不要在后续卡里扩展这些文件，也不要把它们当成活架构。**
> 它们被原样搬到此处（未改一行代码），只是为了让"死文件"这个事实在目录结构上可见，
> 并避免下次有人在 `components/` 里误改它们。删除是**独立的清理改动**，不属于 F1。

## 清单（10 个，共 864 行）

| 文件 | 旧路径 | 行数 | 核实结论 |
|---|---|---|---|
| `ScanToast.tsx` | `src/components/ScanToast.tsx` | 25 | importer 0；`App.tsx:854` 有同名**本地函数** |
| `LibraryModal.tsx` | `src/components/LibraryModal.tsx` | 52 | importer 0；`App.tsx:880` 有同名本地函数 |
| `PasswordModal.tsx` | `src/components/PasswordModal.tsx` | 69 | importer 0；`App.tsx:930` 有同名本地函数 |
| `ErrorBoundary.tsx` | `src/components/ErrorBoundary.tsx` | 56 | importer 0，符号全库 0 命中 |
| `JavdbPanel.tsx` | `src/components/JavdbPanel.tsx` | 44 | importer 0，符号 0 命中 |
| `ManualScrapeModal.tsx` | `src/components/ManualScrapeModal.tsx` | 212 | importer 0（它自己 import 了 3 个活模块，属"死文件引用活模块"） |
| `MovieInfoPanel.tsx` | `src/components/MovieInfoPanel.tsx` | 123 | importer 0；自身有重复 import 残留 |
| `useSearch.ts` | `src/hooks/useSearch.ts` | 57 | importer 0。**注意**：它带全库唯一的 `abortRef` 竞态保护，删前先移植（B11 OBS-1） |
| `polling.ts` | `src/utils/polling.ts` | 26 | importer 0；`createAdaptiveInterval` 全库 0 命中 |
| `vttParser.ts` | `src/utils/vttParser.ts` | 200 | importer 0；与 `features/player/subtitles.ts` 是两套并行方案 |

证据来源：`docs/rust-refactor/specs/frontend-inventory.md` §8（B11 用 import 图 DFS +
`tsc --listFiles` 双重验证）。

## 为什么它们仍在 `tsconfig.json` 的 `include` 里

`tsconfig.json` 的 `include` 含 `legacy`，所以 `npm run typecheck` / `tsc -b` 仍会编译它们
（与搬迁前 `include: ["src"]` 的行为一致）。这是**故意的**：F1 只做目录重组，
不改动编译单元，这样"搬目录"和"删代码"两件事不会混在同一个 diff 里。

## 与 `constants/sortOptions.ts` 的区别

`sortOptions.ts` **不是死文件**（B11 §8.3 实测 3 个 importer：`Favorites.tsx:8`、
`FolderPage.tsx:13`、`Browse.tsx:10`），因此它被搬到了 `sdk/sortOptions.ts` 作为活代码。
