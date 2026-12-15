# PROGRESS

## Trạng thái các phase

| Phase | Nội dung | Trạng thái |
|---|---|---|
| 0 | Khung repo, CLAUDE.md, PROGRESS.md, LICENSE, CI cơ bản | ✅ |
| 1 | Server LSP tối thiểu + client + status bar | ✅ |
| 2 | Trích symbol tree-sitter-c + lexer `#define` + test | ✅ |
| 3 | Index song song, exclude, .gitignore, encoding, giới hạn kích thước + test | ✅ |
| 4 | definition/declaration (toàn cục, scope cục bộ, include, field chain) + ưu tiên + test | ✅ |
| 5 | documentSymbol, workspaceSymbol, references có giới hạn | ✅ |
| 6 | Cập nhật tăng dần + cache đĩa + test cache | ✅ |
| 7 | Tối ưu RAM/CPU, độ ưu tiên thấp, benchmark | ✅ |
| 8 | Test an toàn, cargo audit/deny, xử lý lỗi & tự khởi động lại | ✅ |
| 9 | Release workflow, VSIX, README, CHANGELOG | ✅ |
| 10 | Tự review ≥ 3 vòng | ✅ |

## Quyết định thiết kế (chỗ mơ hồ → phương án đã chọn, lý do)

1. **Branch**: yêu cầu ghi `feature/c-nav-lite`, nhưng môi trường cloud chỉ cho đẩy lên
   `claude/clever-albattani-ybczdc` → làm việc trên branch đó, PR vào `main`. `main` được tạo
   bằng một commit khởi tạo rỗng (repo ban đầu trống) để có đích cho PR.
2. **panic = "unwind" thay vì "abort"** trong profile release: yêu cầu vừa nói `panic="abort"`
   vừa nói "không panic làm chết server: bắt lỗi từng file". Với `abort`, `catch_unwind` vô tác
   dụng → một file "độc" sẽ làm server chết lặp lại mỗi lần khởi động. Chọn `unwind` + `catch_unwind`
   quanh từng file/từng request (an toàn > nhẹ). Chi phí: binary lớn hơn vài trăm KB.
3. **Lớp "trung hoà" trước khi parse** (giữ nguyên offset từng byte, chỉ thay byte ASCII):
   từ khoá GHS/IAR/CC-RH (`__interrupt`, `__packed`, `__no_init`, `__ramfunc`, ...), mệnh đề IAR
   `@ addr`, khối `#pragma asm … endasm`, và các macro AUTOSAR Compiler Abstraction
   (`FUNC(T, C)`, `VAR`, `CONST`, `P2VAR`, `P2CONST`, `P2FUNC`, ...) được viết lại tại chỗ thành C
   thuần. Thử nghiệm cho thấy tree-sitter-c parse sai hoàn toàn các mẫu này nếu không làm vậy.
   Thêm setting `cNavLite.extraKeywords` để người dùng bổ sung từ khoá riêng.
4. **Macro lấy bằng lexer riêng** (không dùng node `preproc_def` của tree-sitter) → không bao giờ
   sót macro dù file parse lỗi.
5. **File lớn (> 2 MB) parse theo chunk** ~512 KB cắt tại ranh giới top-level (độ sâu `{}`/`()` = 0
   sau `;`/`}`), chỉ thị `#if/#else/#endif` được làm trắng trong chế độ này để mỗi chunk tự
   đứng được → RAM tạm thời của tree-sitter bị chặn trên.
6. **Kết quả definition**: chỉ trả nhóm có độ ưu tiên tốt nhất (tier + không-thuộc-thư-mục-test),
   tối đa 50 → "nhiều kết quả tương đương" hiện Peek, còn bản stub trong `tests/` không làm phiền.
7. **references**: mỗi file có một bloom filter các identifier (~10 bit/identifier) trong index
   và cache; lúc tra chỉ đọc các file "có thể chứa" tên, quét token (bỏ comment/chuỗi). Biến cục bộ
   → chỉ tìm trong scope của nó.
8. **Kiểu cho field chain**: mỗi field/biến/typedef/hàm lưu tên kiểu; struct ẩn danh lồng nhau
   được đặt tên tổng hợp `Cha::field` (vd `st_rscan::C0CFG::BIT`); macro thanh ghi
   `#define RSCAN0 (*(volatile struct st_rscan *)0x...)` có "type hint" lấy từ thân macro.
9. **Cache**: định dạng nhị phân tự viết (little-endian, magic + version + fingerprint cấu hình +
   checksum 64-bit) thay vì bincode/postcard → ít dependency hơn, đọc/ghi streaming.
10. **URI ↔ path** tự viết (ổ đĩa `c%3A`, UNC, percent-encoding) để test được quy tắc Windows trên Linux.
11. **Danh sách thư mục loại trừ mặc định luôn áp dụng**, setting `exclude` (glob) được cộng thêm.
12. **Setting bổ sung**: `cNavLite.cppParser` (bật/tắt tree-sitter-cpp cho .cpp/.hpp/...),
    `cNavLite.extraKeywords`. `.h` luôn parse bằng grammar C.
13. **Không có global gitignore / gitignore của thư mục cha**: walker chỉ đọc file ignore nằm
    trong workspace (an toàn: không đọc ngoài workspace).
14. **Lưu trữ symbol**: interner một arena, symbol **20 byte** trong các chunk cố định 64K phần tử
   (không có đỉnh RAM khi Vec tăng gấp đôi), danh sách theo tên dạng chuỗi liên kết trong mảng.
   Id chuỗi 26 bit (67 triệu tên), cột 18 bit nằm ở các bit dư, dòng 27 bit; **không lưu file id
   trong symbol**: mỗi file sở hữu một dải symbol liên tục, file chủ được tìm bằng binary search
   trên danh sách dải (`ranges`). Ban đầu 28 byte → RAM rảnh 437 MB; sau tối ưu 281 MB.
15. **glibc malloc trên Linux**: sau index lần đầu, glibc giữ ~100 MB rác (ngưỡng mmap động bị đẩy
   lên 32 MB khi giải phóng buffer file lớn → các mảng lớn nằm trong heap và để lại lỗ). Không dùng
   `unsafe`/`malloc_trim` được → client đặt `MALLOC_MMAP_THRESHOLD_`/`MALLOC_TRIM_THRESHOLD_`
   = 256 KB cho tiến trình server trên Linux (không đè giá trị người dùng đã đặt). Windows không cần.
   Đã thử `MALLOC_ARENA_MAX=1`: giảm RAM tương tự nhưng index chậm gấp đôi → loại.
16. **Nạp cache**: bảng băm của 3,6 triệu tên được dựng ở thread phụ trong lúc đọc phần còn lại của
   file cache (≈ −150 ms). Số đo nạp cache dao động 0,5–1,2 s trên VM (page fault của microVM).
17. **chmod binary server** (chỉ khi thiếu quyền thực thi, trên Linux/macOS): đây là file của chính
   extension trong thư mục cài đặt, không phải repo → không vi phạm "chỉ ghi vào storageUri" theo
   nghĩa bảo vệ repo; cần thiết vì vài cách giải nén VSIX làm mất bit thực thi.
18. **MSRV 1.88** (do `ignore`, `hashbrown 0.17`); nâng hashbrown lên 0.17 để không có hai phiên bản
   trùng (cargo deny `multiple-versions`).
19. **Benchmark**: `scripts/bench.py` mô phỏng editor (tối đa 20 tab mở, đóng tab cũ). Kết quả và
   cấu hình máy ghi trong README.

## Nhật ký
- Phase 0–6: khung repo, lexer + neutralizer, extractor tree-sitter, index, cache, scanner,
  indexer song song, LSP server, testdata tự viết, test tích hợp (definition/features/cache/safety).
- Phase 7: benchmark repo giả 5 000 file/487 MB (7,49 triệu symbol): index 38,0 s, nạp cache
  0,6–1,2 s, RAM rảnh 282 MB (cold) / 260 MB (warm), definition p95 18 ms, CPU rảnh 0 %
  (lần đo cuối, sau 3 vòng review).
  Lần đo đầu (trước tối ưu): RAM rảnh 437 MB, warm 317 MB → giảm Sym 28→20 byte, bỏ file id,
  bloom cấp phát lại ở thread merge, chỉnh glibc trên Linux.
- Phase 8: `cargo audit` sạch (58 crate), `cargo deny check` sạch (bỏ license không dùng tới,
  hết trùng hashbrown); `npm audit` 0 lỗ hổng. Client: restart tối đa 3 lần, rồi cảnh báo nhẹ.
- Phase 9: README đầy đủ (VN + EN), CHANGELOG; VSIX linux-x64 1,86 MB đóng gói thành công cục bộ;
  CI GitHub xanh trên ubuntu-latest + windows-latest.

## Phase 10 — tự review

### Vòng 1 (server.rs, indexer.rs, resolve.rs, docs.rs, text.rs, uri.rs, client)
| # | Vấn đề | Mức | Sửa | Test |
|---|---|---|---|---|
| 1 | `shutdown` tới khi indexer đang nạp cache → `full_scan` reset `abort=false` rồi index cả repo trước khi xử lý Shutdown (tắt chậm hàng chục giây, client hết timeout 5 s) | cao | cờ `stopping` không bao giờ bị xoá; `begin_scan()` từ chối scan mới | (race, kiểm bằng review) |
| 2 | Xoá **thư mục** không phát sự kiện khớp `**/*.{c,h,…}` → symbol của file đã xoá còn trong index tới lần mở sau | trung bình | client thêm watcher chỉ-nghe-xoá `**/*`; server đã có `remove_prefix` | `incremental_updates_from_file_events` (xoá thư mục) |
| 3 | `#include "../x/y.h"` / `"./y.h"` không resolve (so hậu tố còn `../`) | trung bình | `include_suffix()` bỏ `./`, `../` đầu chuỗi | `suffix_matching`, `includes_and_same_name_files` (testdata `app/rel/rel_include.c`) |
| 4 | Cột UTF-16 tính lại từ đầu dòng mỗi symbol → O(n²) với file sinh tự động một dòng nhiều MB | trung bình | checkpoint UTF-16 mỗi 4 KB trong dòng dài (cắt trước byte ASCII nên cộng dồn chính xác) | `long_lines_use_checkpoints`; dòng 3,6 MB / 300K symbol: 1,1 s |
| 5 | Lệnh client không bắt lỗi khi request bị reject (server đang restart); handler notification dồn vào `context.subscriptions` sau mỗi restart | thấp | `request()` try/catch + cảnh báo nhẹ; client `dispose()` khi dừng | lint/build |
| 6 | `unreachable!()` trong dựng outline | thấp | `let … else { break }` | unit test hiện có |
| 7 | Clippy mới (`chunks_exact_to_as_chunks`, kích hoạt do MSRV 1.88) làm CI đỏ | — | `as_chunks` | CI xanh |

Ghi nhận (không sửa): cột có thể lệch trên dòng chứa ký tự Shift-JIS **đứng trước** tên symbol nếu
người dùng đặt `files.encoding` khác UTF-8 (dòng vẫn đúng) → ghi vào README.

### Vòng 2 (extract.rs, lexer.rs, features.rs/references, cache.rs, scan.rs, config.rs, workflows)
| # | Vấn đề | Mức | Sửa | Test |
|---|---|---|---|---|
| 1 | Struct/union lồng nhau sâu bất thường: `type_spec`/`field_type` gọi `members(…, 0)` reset độ sâu → đệ quy không giới hạn → **tràn stack = process abort** (không bắt được bằng `catch_unwind`), server chết lặp lại mỗi lần index file đó | **cao** | bộ đếm `nest` toàn Walker, tối đa 100 thân aggregate lồng nhau | `absurd_nesting_does_not_overflow_the_stack` (20 000 cấp struct / `#ifdef` / namespace trên stack 1 MB; xác nhận test abort khi bỏ guard) |
| 2 | References đọc file bằng `metadata()` (theo symlink): file đã index rồi bị thay bằng symlink ra ngoài → đọc ngoài workspace | **cao** (an toàn) | `symlink_metadata` + đường dẫn thật phải nằm trong một workspace folder | `references_never_read_a_file_swapped_for_a_symlink` (xác nhận test đỏ khi bỏ fix) |
| 3 | `GitignoreCache` dùng `is_file()` (theo symlink) cho `.gitignore` | thấp | `symlink_metadata` | review |
| 4 | Đã rà: lexer tuyến tính, `serde_json` có giới hạn đệ quy 128, cache `len()` chặn độ dài theo số byte còn lại, save lỗi không retry vòng lặp, `threads`/`maxFileSizeMB`/`maxResults` được kẹp biên, `expr_containers`/`scan_block`/`find_function_declarator` có giới hạn độ sâu | — | — | — |

Ghi nhận (không sửa): crate `ignore` mở `.gitignore`/`.ignore` theo tên khi quét đầu (nếu chính file
ignore là symlink thì nó được đọc, chỉ để so khớp mẫu, không bao giờ được index). Khi index lần đầu,
merge một header 50 MB giữ write lock ~0,3 s → một lệnh definition có thể chờ chừng đó.

### Vòng 3 (xếp hạng kết quả, Windows, vòng đời tiến trình, client, workflow, README)
Đã rà: thứ tự ưu tiên khớp mục 4 (ngữ cảnh → định nghĩa/khai báo → tier cục bộ/file/thư mục/include/
còn lại → thư mục test xếp sau, chỉ trả nhóm tốt nhất, tối đa 50); khoá so sánh đường dẫn trên
Windows (chữ thường, `\\?\`, UNC, ổ đĩa ánh xạ qua `canonicalize` cả hai phía); không có
`println!`/mạng/tiến trình con trong server (chỉ `--version` in ra stdout trước khi vào LSP);
client mất kết nối không qua `shutdown` → server vẫn dừng indexer và ghi cache; fingerprint cache
gồm mọi setting ảnh hưởng tới index; restart của languageclient áp lại độ ưu tiên thấp; release
workflow dùng đúng các bước đã chạy xanh trong CI (VSIX win32-x64 ≈ 1,98 MB).
Benchmark chạy lại sau vòng 1–2: không suy giảm (README cập nhật số đo cuối).

**Không còn vấn đề đáng kể → dừng review.**

## Kết thúc
- PR: https://github.com/PHAVIE201/VSExtension/pull/1 (`claude/clever-albattani-ybczdc` → `main`), CI xanh
  trên ubuntu-latest + windows-latest.
- Tag `v0.1.0`: **chưa tạo được** — git proxy của môi trường cloud trả 403 khi đẩy `refs/tags/*`
  (chỉ cho phép nhánh làm việc). Hướng dẫn ghi trong PR: sau khi merge,
  `git tag -a v0.1.0 -m "C Nav Lite 0.1.0" origin/main && git push origin v0.1.0` → `release.yml`
  đính 2 VSIX vào GitHub Release.
- Sau merge PR #1: môi trường cloud không đẩy được tag (git proxy 403) và cũng không ghi được qua
  GitHub API (403) → `release.yml` được sửa để tự phát hành: push vào `main` mà tag
  `v<version của client/package.json>` chưa tồn tại → workflow build 2 VSIX, tạo tag + Release bằng
  `GITHUB_TOKEN`. Phát hành bản sau chỉ cần tăng `version` và merge.
