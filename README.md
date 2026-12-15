# C Nav Lite

**Go to Definition siêu nhẹ cho C/C++ nhúng** — kiểu "Tag Parser": quét cả repo, tra theo tên,
nhảy được tới định nghĩa nằm sâu trong repo (kể cả header thanh ghi hàng chục MB), **không cần build,
không cần `compile_commands.json`**, không IntelliSense.

Viết cho firmware nhúng (driver CAN/LIN/FlexRay cho MCU Renesas, compiler GHS / IAR / CC-RH), chạy
tốt qua **VS Code Remote-SSH tới máy Windows x64**.

> English summary at the [end of this file](#english-summary).

## Tính năng

| Tính năng | Ghi chú |
|---|---|
| **Go to Definition** (F12) | hàm (ưu tiên thân hàm, không có thì prototype), biến toàn cục (định nghĩa rồi `extern`), macro `#define` (object-like + function-like), struct/union/enum tag, typedef, hằng enum, field (kể cả struct thanh ghi lồng nhau, union, bitfield), biến cục bộ & tham số (theo scope), `#include "x.h"` / `<x.h>` |
| **Go to Declaration** | prototype / `extern` / forward declaration |
| **Outline** (documentSymbol) | hàm, macro, struct/union/enum (+ field, hằng enum), typedef, biến toàn cục |
| **Go to Symbol in Workspace** (Ctrl+T) | prefix + fuzzy đơn giản, tối đa 200 kết quả (cấu hình được) |
| **Find All References** (Shift+F12) | so khớp token theo tên (bỏ comment/chuỗi), tối đa 500, tắt được |

Truy cập field `a.b`, `p->b`, `p->x.y.b`, `RSCAN0.C0CFG.BIT.BRP`: suy kiểu rẻ (biến cục bộ, tham
số, biến toàn cục, macro thanh ghi kiểu `#define RSCAN0 (*(volatile struct st_rscan *)0xFFD00000)`,
typedef, giá trị trả về của hàm) rồi đi theo chuỗi field; không suy được thì trả mọi field cùng tên.

Thứ tự ưu tiên khi trùng tên: scope cục bộ → cùng file → cùng thư mục → file được `#include` trực
tiếp → phần còn lại của repo; định nghĩa trước khai báo; thư mục `test/sample/example…` xếp sau.
Nhiều kết quả tương đương → VS Code hiện Peek (tối đa 50).

**Không làm** (cố ý): completion, hover, diagnostics, formatting, rename, semantic tokens, code
lens, inlay hints. Dùng song song được với extension C/C++ của Microsoft hoặc clangd — VS Code tự
gộp kết quả.

Chịu được những thứ hay làm parser "ngã": `__interrupt`, `__packed`, `__no_init`, `__ramfunc`,
`#pragma` lạ, `_Pragma(...)`, IAR `@ 0xFFFF0000`, khối `#pragma asm … endasm`, macro AUTOSAR
(`FUNC(void, CODE)`, `P2VAR(...)`, `P2FUNC(...)`), file Shift-JIS / Latin-1, CRLF. Macro được lấy
bằng một lexer riêng nên không bao giờ bị sót kể cả khi file parse lỗi. Có setting
`cNavLite.extraKeywords` cho từ khoá riêng của bạn.

## Cài đặt

Không cần Rust, Node hay công cụ nào khác: server đã được biên dịch sẵn và đóng kèm trong VSIX.

1. Vào trang [Releases](https://github.com/PHAVIE201/VSExtension/releases) và tải
   `c-nav-lite-win32-x64-<version>.vsix` (máy Windows x64) hoặc `c-nav-lite-linux-x64-<version>.vsix`.
2. Trong VS Code: **Extensions** (Ctrl+Shift+X) → nút **"…"** → **Install from VSIX…** → chọn file.
3. **Remote-SSH**: kết nối vào máy remote **trước**, rồi làm bước 2. Extension có
   `extensionKind: ["workspace"]` nên VS Code cài nó **vào máy remote** (nơi chứa code). Trong
   danh sách Extensions nó nằm ở mục *SSH: &lt;host&gt; — Installed*. Chọn đúng gói theo hệ điều
   hành của máy remote (Windows remote → `win32-x64`).
4. Mở một file `.c`/`.h` — extension tự kích hoạt (chỉ với file C/C++). Status bar hiện
   `C Nav: indexing 1234/5000` rồi `C Nav: 5000 files`. Bấm vào để xem log.

Trong lúc index lần đầu, Go to Definition vẫn trả lời cho file đang mở (scope cục bộ + file hiện tại).

### Gỡ cài đặt / tắt tạm

- Gỡ: Extensions → C Nav Lite → **Uninstall** (với Remote-SSH, gỡ ở mục của máy remote).
- Tắt tạm: đặt `"cNavLite.enable": false` (User hoặc Workspace settings) — server dừng ngay, bật lại
  là chạy lại. Hoặc Extensions → C Nav Lite → **Disable (Workspace)**.

### Cache nằm ở đâu, xoá thế nào

Index được lưu thành **một file duy nhất** `c-nav-lite.index` trong *workspace storage* riêng của
extension (`context.storageUri`), **không bao giờ trong thư mục repo**:

| Máy chạy extension | Đường dẫn |
|---|---|
| Windows (local) | `%APPDATA%\Code\User\workspaceStorage\<id>\phavie201.c-nav-lite\` |
| Windows qua Remote-SSH | `%USERPROFILE%\.vscode-server\data\User\workspaceStorage\<id>\phavie201.c-nav-lite\` |
| Linux qua Remote-SSH | `~/.vscode-server/data/User/workspaceStorage/<id>/phavie201.c-nav-lite/` |
| Linux (local) | `~/.config/Code/User/workspaceStorage/<id>/phavie201.c-nav-lite/` |

Xoá: lệnh **C Nav: Clear Cache** (hoặc xoá file trên). Cache hỏng / khác phiên bản / đổi setting
ảnh hưởng tới index → tự bỏ và index lại. Không mở thư mục nào (chỉ mở file lẻ) → không ghi cache.

## Lệnh

| Lệnh | Tác dụng |
|---|---|
| C Nav: Rebuild Index | Index lại toàn bộ |
| C Nav: Show Log | Mở Output "C Nav Lite" |
| C Nav: Clear Cache | Xoá file cache (index trong RAM giữ nguyên) |
| C Nav: Show Index Stats | Số file, số symbol, RAM ước tính, thời gian index/nạp cache |

## Settings

| Setting | Mặc định | Ý nghĩa |
|---|---|---|
| `cNavLite.enable` | `true` | Bật/tắt extension |
| `cNavLite.exclude` | `[]` | Glob cần bỏ qua, **cộng thêm** vào danh sách mặc định `.git .svn .vs .vscode .cache node_modules build out Debug Release` và `.gitignore` |
| `cNavLite.fileExtensions` | `c h cpp hpp cc hh inc` | Đuôi file được index |
| `cNavLite.maxFileSizeMB` | `64` | Bỏ qua (và ghi log) file lớn hơn |
| `cNavLite.threads` | `2` | Số thread index (tối đa = số core) |
| `cNavLite.lowPriority` | `true` | Chạy server ở độ ưu tiên *below normal* |
| `cNavLite.references.enable` | `true` | Bật Find All References |
| `cNavLite.references.maxResults` | `500` | Giới hạn references |
| `cNavLite.workspaceSymbol.maxResults` | `200` | Giới hạn Go to Symbol in Workspace |
| `cNavLite.deprioritizeFolders` | `test tests sample samples example examples` | Kết quả trong các thư mục này xếp sau |
| `cNavLite.logLevel` | `error` | `error` / `info` / `debug` |
| `cNavLite.cppParser` | `true` | Dùng grammar C++ cho `.cpp/.hpp/.cc/.hh` (`.h` luôn là C) |
| `cNavLite.extraKeywords` | `[]` | Từ khoá compiler riêng coi như khoảng trắng; thêm `()` để bỏ cả đối số, vd `"__attr()"` |

## Giới hạn đã biết

- Tra **theo tên** (kiểu Tag Parser), không phải trình biên dịch: không hiểu overload C++, template,
  `using`/namespace chỉ ở mức đơn giản.
- `#ifdef` / `#if` **không được đánh giá** theo cấu hình build: symbol ở mọi nhánh đều được index,
  nên một tên có thể có nhiều định nghĩa (Peek sẽ liệt kê).
- Macro lồng nhau / macro sinh tên (`##`, `CONCAT(a,b)`) không được khai triển; symbol do macro tạo
  ra không có trong index. Macro AUTOSAR phổ biến được xử lý riêng.
- Suy kiểu cho chuỗi field chỉ ở mức rẻ; không suy được thì trả mọi field cùng tên.
- References là so khớp token theo tên (có lọc theo scope với biến cục bộ), không phân biệt ngữ nghĩa.
- Vị trí cột tối đa 262 143, dòng tối đa 134 triệu (file bệnh lý mới chạm tới).
- Symlink bị bỏ qua (an toàn: không đọc ngoài workspace).
- Vị trí tính theo cách VS Code hiển thị file mở dạng UTF-8 (mặc định). Nếu bạn đặt `files.encoding`
  khác (vd `shiftjis`) thì cột có thể lệch trên những dòng có ký tự đa byte **đứng trước** tên symbol
  (dòng vẫn đúng).
- Đổi tên/di chuyển cả thư mục: file trong thư mục mới được index ở lần mở workspace sau, hoặc chạy
  **C Nav: Rebuild Index** ngay.

## Hiệu năng (đo thật)

Dữ liệu: repo C **sinh tự động** bởi `scripts/gen_fake_repo.py` — 5 000 file, 487 MB, gồm 5 header
thanh ghi kiểu iodefine 20/30/40/50/30 MB (struct thanh ghi lồng union + bitfield, macro địa chỉ) và
2 495 module `.c/.h` → **7,49 triệu symbol, 3,6 triệu tên khác nhau**. Đo bằng `scripts/bench.py`
(server release, 2 thread index, client mô phỏng tối đa 20 tab mở). Máy: VM Linux 4 vCPU Xeon
2,3 GHz, 16 GB RAM.

| Chỉ số | Mục tiêu | Kết quả |
|---|---|---|
| Index lần đầu (2 thread) | < 60 s | **38,0 s** (CPU 77 s) |
| Nạp lại từ cache (khởi động lại cửa sổ) | < 2 s | **0,6 – 1,2 s** (cache 190 MB) |
| RAM server lúc rảnh sau index lần đầu | < 300 MB | **282 MB** (đỉnh lúc index 326 MB) |
| RAM server lúc rảnh khi nạp từ cache | < 300 MB | **260 MB** |
| RAM sau 1 000 lệnh definition (20 tab mở) | — | 302 MB |
| Go to Definition p50 / p95 / max (1 000 truy vấn ngẫu nhiên) | p95 < 50 ms | **0,21 / 18,0 / 102 ms** |
| Go to Symbol in Workspace | — | 86 ms |
| CPU lúc rảnh | 0 % | **0,0 %** (không polling) |
| Kích thước VSIX | < 10 MB | linux-x64 ~1,9 MB; binary server ~7,4 MB trước nén |

Ghi chú: trên Linux, client chạy server với `MALLOC_MMAP_THRESHOLD_`/`MALLOC_TRIM_THRESHOLD_`
(glibc giữ lại ~100 MB rác sau khi index nếu không chỉnh); Windows dùng heap của hệ điều hành, không
cần chỉnh. Repo thật thường ít symbol hơn dữ liệu giả này (header giả được sinh dày đặc cố ý).

Tự đo lại:

```bash
python3 scripts/gen_fake_repo.py /tmp/fake
```

```bash
(cd server && cargo build --release) && python3 scripts/bench.py /tmp/fake
```

## Cam kết an toàn

- **Chỉ đọc repo.** Không tạo, sửa, xoá, đổi tên file nào trong workspace. Thứ duy nhất được ghi là
  file cache trong storage riêng của extension (ghi file tạm rồi rename, tối đa 1 lần/30 s). Server
  từ chối dùng storage nếu nó nằm trong workspace. Có test tự động chụp danh sách file + mtime + hash
  của workspace trước/sau và khẳng định không đổi một byte.
- **Không mạng, không telemetry**, không tải gì lúc chạy, không gọi shell, không sinh tiến trình nào
  ngoài server (client chỉ `spawn` đúng binary đóng kèm với `shell: false`).
- **Không đọc ngoài workspace**: bỏ qua symlink, kiểm tra đường dẫn thật trước khi đọc; chỉ đọc
  `.gitignore` nằm trong workspace.
- Không đăng ký formatter, không phím tắt, không đổi setting của bạn hay extension khác; chỉ kích
  hoạt với `onLanguage:c` / `onLanguage:cpp`.
- Server Rust với `#![forbid(unsafe_code)]`; lỗi ở một file → log và bỏ qua file đó; server chết →
  client khởi động lại tối đa 3 lần rồi báo nhẹ nhàng.
- Dependency tối thiểu, giấy phép MIT/Apache-compatible, phiên bản khoá (`Cargo.lock`,
  `package-lock.json`); CI chạy `cargo audit`, `cargo deny`, `npm audit`.

## Build từ mã nguồn

```bash
cd server && cargo test --release && cargo build --release
```

```bash
cd client && npm ci && mkdir -p bin && cp ../server/target/release/c-nav-lite-server bin/ && npx vsce package --target linux-x64
```

Release: workflow `release.yml` build server cho `x86_64-pc-windows-msvc` và
`x86_64-unknown-linux-gnu`, đóng gói `c-nav-lite-win32-x64-*.vsix` + `c-nav-lite-linux-x64-*.vsix`
và đính vào GitHub Release — tự động khi merge vào `main` một `version` mới trong
`client/package.json` (tag `v<version>` được workflow tạo), hoặc khi đẩy tag `v*`. Cấu trúc repo: `server/` (Rust LSP), `client/` (extension TypeScript),
`testdata/` (C tự viết), `scripts/` (sinh testdata, repo giả, benchmark), `.github/workflows/`.

## English summary

**C Nav Lite** is a lightweight, tag-parser style *Go to Definition* for embedded C/C++ (huge
register headers, GHS/IAR/CC-RH keywords, AUTOSAR macros, Shift-JIS/Latin-1 sources). It needs no
build and no `compile_commands.json`. A small Rust language server (tree-sitter, bundled in the
platform-specific VSIX) indexes the whole workspace by name and answers definition, declaration,
document/workspace symbols and (bounded) references, ranking local scope > same file > same folder >
directly included files > rest, definitions before declarations, test/sample folders last.

- **Install**: download the `win32-x64` (or `linux-x64`) VSIX from GitHub Releases → Extensions →
  "…" → *Install from VSIX…*. With Remote-SSH, connect first: the extension is a *workspace*
  extension and installs on the remote machine.
- **Disable / uninstall**: `"cNavLite.enable": false`, or Disable/Uninstall in the Extensions view.
- **Cache**: one file `c-nav-lite.index` in the extension's workspace storage (never in the repo);
  *C Nav: Clear Cache* removes it.
- **Benchmark** (generated 5,000-file / 487 MB repo, 7.5 M symbols, 2 threads): first index 38.0 s,
  reload from cache 0.6–1.2 s, idle RAM 282 MB (260 MB after a cache load), definition p95 18 ms,
  0 % idle CPU.
- **Safety**: read-only on the repository, no network, no telemetry, no child processes besides the
  server, no symlinks followed, `#![forbid(unsafe_code)]`, audited dependencies.
- **Limitations**: name-based lookup; `#if` configurations are not evaluated; macro-generated names
  are not expanded.

License: [MIT](LICENSE).
