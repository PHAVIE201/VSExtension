# Changelog

Định dạng theo [Keep a Changelog](https://keepachangelog.com/), phiên bản theo [SemVer](https://semver.org/).

## [0.1.0] — 2026-12-15

Bản phát hành đầu tiên.

### Added
- Rust language server (`c-nav-lite-server`, `#![forbid(unsafe_code)]`) dựa trên tree-sitter-c /
  tree-sitter-cpp, đóng kèm trong VSIX theo nền tảng (`win32-x64`, `linux-x64`).
- Go to Definition cho hàm, biến toàn cục, macro, struct/union/enum, typedef, hằng enum, field (kể
  cả struct thanh ghi lồng nhau, union, bitfield, chuỗi `p->a.b.c` với suy kiểu rẻ), biến cục
  bộ/tham số theo scope, `#include`.
- Go to Declaration, Outline (documentSymbol), Go to Symbol in Workspace (prefix + fuzzy, tối đa
  200), Find All References (token match + bloom filter theo file, tối đa 500, tắt được).
- Quy tắc ưu tiên: scope cục bộ > cùng file > cùng thư mục > file include trực tiếp > còn lại;
  định nghĩa > khai báo; thư mục test/sample/example xếp sau.
- Lớp "trung hoà" giữ nguyên offset cho từ khoá GHS/IAR/CC-RH, `#pragma`/`_Pragma`, IAR `@ addr`,
  `#pragma asm`, macro AUTOSAR Compiler Abstraction; lexer `#define` độc lập với parse; setting
  `extraKeywords`.
- Đọc file dạng bytes (Shift-JIS, Latin-1), vị trí UTF-16 chuẩn LSP, CRLF; file lớn parse theo chunk.
- Index song song có giới hạn thread, tôn trọng `.gitignore` + exclude, bỏ symlink, giới hạn kích
  thước file; cập nhật tăng dần (watched files, didSave, didOpen; debounce 300 ms).
- Cache nhị phân một file trong `storageUri` (version + fingerprint cấu hình + checksum, ghi
  tmp + rename, tối đa 1 lần/30 s); không bao giờ ghi vào repo.
- Client tối thiểu: status bar, 4 lệnh (Rebuild Index, Show Log, Clear Cache, Show Index Stats),
  độ ưu tiên tiến trình thấp, tự khởi động lại server tối đa 3 lần.
- CI (Linux + Windows: fmt, clippy, test, cargo audit, cargo deny, npm audit, đóng gói thử) và
  release workflow sinh VSIX đính vào GitHub Release.
- Script sinh repo giả 5 000 file / ~500 MB và benchmark.
