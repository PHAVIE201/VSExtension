# CLAUDE.md — C Nav Lite (tóm tắt yêu cầu gốc cho các phiên sau)

## Mục tiêu
VS Code extension **"C Nav Lite"** (id `c-nav-lite`): chỉ làm **Go to Definition kiểu Tag Parser** cho
C/C++ nhúng (firmware CAN/LIN/FlexRay cho MCU Renesas; compiler GHS/IAR/CC-RH; header thanh ghi
hàng chục MB). Không cần build, không cần `compile_commands.json`. KHÔNG làm IntelliSense,
completion, hover, diagnostics, formatting, rename, semantic tokens, code lens, inlay hints.
Ưu tiên: **an toàn > nhẹ > nhanh > nhiều tính năng**. Chạy phía remote (Remote-SSH tới Windows x64).

## Kiến trúc
- `server/`: Rust, crate `c-nav-lite-server` (lib `c_nav_lite`), `lsp-server` + `lsp-types` đồng bộ,
  `tree-sitter` + `tree-sitter-c` (+ `tree-sitter-cpp`, tắt được bằng setting `cppParser`).
  `#![forbid(unsafe_code)]`. Một tiến trình server / cửa sổ; không sinh tiến trình con.
- `client/`: TypeScript tối thiểu (`vscode-languageclient`): khởi động server (độ ưu tiên thấp),
  truyền cấu hình, status bar, 4 lệnh. `extensionKind: ["workspace"]`, kích hoạt `onLanguage:c/cpp`.
- VSIX theo nền tảng kèm binary: `win32-x64` (bắt buộc) + `linux-x64`.

## Tính năng
definition (hàm, biến toàn cục, macro, struct/union/enum, typedef, enum const, field kể cả struct
thanh ghi lồng nhau/bitfield, biến cục bộ/tham số theo scope, `#include`), declaration,
documentSymbol, workspace/symbol (prefix + fuzzy, max 200), references (token match, max 500, tắt được).
Ưu tiên kết quả: scope cục bộ > cùng file > cùng thư mục > file include trực tiếp > còn lại;
định nghĩa > khai báo; thư mục test/sample/example xếp sau. Tối đa 50 kết quả (Peek).
Field chain `p->a.b.c`: suy kiểu rẻ (biến cục bộ/toàn cục/macro thanh ghi) rồi lọc theo struct.

## Index & cache
Quét theo đuôi (.c .h .cpp .hpp .cc .hh .inc), tôn trọng `.gitignore`, loại `.git .svn .vs .vscode
.cache node_modules build out Debug Release` + glob `exclude`. Đọc BYTES (không giả định UTF-8),
vị trí LSP UTF-16, CRLF. Bỏ file > `maxFileSizeMB` (64). Lexer `#define` độc lập với parse.
Thread pool giới hạn (`threads`, mặc định 2). Cập nhật tăng dần (watched files/didSave/didOpen,
mtime+size, debounce 300 ms). Cache MỘT file nhị phân trong `context.storageUri` (version +
checksum, ghi tmp + rename, ≤ 1 lần/30 s). KHÔNG BAO GIỜ ghi vào repo.

## Mục tiêu hiệu năng
Repo ~5.000 file / ~500 MB (vài header 20–50 MB): index đầu < 60 s (2 thread), nạp cache < 2 s,
RAM rảnh < 300 MB, definition p95 < 50 ms, 0% CPU khi rảnh.

## An toàn (bắt buộc)
Chỉ đọc repo; không mạng, không telemetry, không tiến trình con ngoài server, không đọc ngoài
workspace (không theo symlink), không formatter/keybinding/đổi setting. Server chết → client
restart tối đa 3 lần rồi báo nhẹ nhàng. `cargo audit`, `cargo deny`, `npm audit` trong CI.
Dữ liệu test: chỉ code C tự viết/sinh tự động.

## Settings (`cNavLite.`)
enable, exclude, fileExtensions, maxFileSizeMB, threads, lowPriority, references.enable,
references.maxResults, workspaceSymbol.maxResults, deprioritizeFolders, logLevel
(+ bổ sung: cppParser, extraKeywords — xem PROGRESS.md).

## Quy trình
Phase 0–10 (xem PROGRESS.md). Mỗi phase: code → test → commit → cập nhật PROGRESS.md.
Phase 10 = tự review ≥ 3 vòng. Cuối cùng: PR vào `main` + tag `v0.1.0` (release workflow sinh VSIX).

## Lệnh hữu ích
- `cd server && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test --release`
- `python3 scripts/make_testdata.py` (tái tạo testdata), `python3 scripts/gen_fake_repo.py` + `python3 scripts/bench.py` (benchmark)
- `cd client && npm ci && npm run lint && npm run build && npx vsce package --target linux-x64`
