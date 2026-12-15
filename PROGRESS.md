# PROGRESS

## Trạng thái các phase

| Phase | Nội dung | Trạng thái |
|---|---|---|
| 0 | Khung repo, CLAUDE.md, PROGRESS.md, LICENSE, CI cơ bản | ✅ |
| 1 | Server LSP tối thiểu + client + status bar | 🔄 (server xong, client đang làm) |
| 2 | Trích symbol tree-sitter-c + lexer `#define` + test | ✅ |
| 3 | Index song song, exclude, .gitignore, encoding, giới hạn kích thước + test | ✅ |
| 4 | definition/declaration (toàn cục, scope cục bộ, include, field chain) + ưu tiên + test | ✅ |
| 5 | documentSymbol, workspaceSymbol, references có giới hạn | ✅ |
| 6 | Cập nhật tăng dần + cache đĩa + test cache | ✅ |
| 7 | Tối ưu RAM/CPU, độ ưu tiên thấp, benchmark | ⏳ |
| 8 | Test an toàn, cargo audit/deny, xử lý lỗi & tự khởi động lại | 🔄 (test an toàn xong) |
| 9 | Release workflow, VSIX, README, CHANGELOG | ⏳ |
| 10 | Tự review ≥ 3 vòng | ⏳ |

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
14. **Lưu trữ symbol**: interner một arena, symbol 28 byte trong các chunk cố định 64K phần tử
   (không có đỉnh RAM khi Vec tăng gấp đôi), danh sách theo tên dạng chuỗi liên kết trong mảng.

## Nhật ký
- Phase 0–6: khung repo, lexer + neutralizer, extractor tree-sitter, index, cache, scanner,
  indexer song song, LSP server, testdata tự viết, test tích hợp (definition/features/cache/safety).
