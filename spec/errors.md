# Mã lỗi của `prom check`

`E` là lỗi: `prom check` thoát với mã 1. `W` là cảnh báo: chương trình vẫn hợp lệ nhưng có chỗ đáng xem lại.
Thông báo lỗi in ra bằng tiếng Anh, giống các trình biên dịch khác, để tra cứu và tìm kiếm dễ hơn.

## Từ vựng (E00xx)

| Mã | Nghĩa |
|---|---|
| E0001 | Ký tự không hợp lệ trong phần cấu trúc (ví dụ `!` đứng một mình, dùng `not` hoặc `!=`) |
| E0002 | Tên không phải ASCII, như `fn đặt_hàng`. Chữ có dấu chỉ dùng trong prompt và chuỗi mô tả |
| E0003 | Dùng tab để thụt lề |
| E0004 | Thụt lề không khớp với khối nào bên ngoài |
| E0005 | Số nguyên quá lớn |
| E0006 | Chuỗi chưa đóng ngoặc kép |
| E0007 | Escape không hợp lệ trong chuỗi (chỉ có `\" \\ \n \t`) |

## Cú pháp (E01xx)

| Mã | Nghĩa |
|---|---|
| E0100 | Gặp token không mong đợi |
| E0101 | File không bắt đầu bằng `module` |
| E0102 | Dùng keyword giữ chỗ (`ensure`, `rule`, `state`, `tools`, `serve`) |
| E0103 | Thụt lề ở cấp cao nhất của file |
| E0104 | `use ... from` với tên có dấu chấm |
| E0105 | Một hàm có hai khối `examples` |
| E0106 | Có câu lệnh sau khối `examples` |
| E0107 | `input:`, `given:`, `path:`, `fails:` nằm ngoài khối `examples` |
| E0108 | Viết `step` trên nhánh một dòng của `match` |
| E0109 | `step` không có khối prompt |
| E0110 | Một trường của ví dụ bị ghi hai lần |
| E0111 | Trường lạ trong ví dụ |
| E0112 | So sánh nối tiếp như `a < b < c` |

## Module và khai báo (E02xx)

| Mã | Nghĩa |
|---|---|
| E0200 | Không mở được file cần kiểm tra |
| E0201 | Không tìm thấy file được `use ... from` |
| E0202 | Import vòng tròn |
| E0203 | Module chuẩn không tồn tại (`use prom.xyz`) |
| E0204 | Import hai lần cùng một tên |
| E0210 | Trùng tên khai báo trong module, trùng tên import, hoặc trùng tên kiểu có sẵn |
| E0211 | Kiểu không tồn tại |
| E0212 | Trùng tên trường của `type` hoặc giá trị của `enum` |
| E0213 | `enum` không có giá trị nào |
| E0220 | `provider` viết sai dạng, hoặc tạo provider ngoài khai báo `provider` |
| E0221 | Dùng `prom.aiProvider` mà chưa `use prom.aiProvider` |
| E0222 | Loại provider không tồn tại |
| E0223 | Cấu hình provider sai: thiếu `model`, tùy chọn lạ, hoặc sai kiểu |
| E0224 | Provider không tồn tại (trong `using` hoặc bí danh) |
| E0225 | `step` không có `using` và module không khai báo `provider default` |
| E0226 | Provider là bí danh của chính nó |
| E0230 | `knowledge` không phải dạng `file("...")` |
| E0231 | Không tìm thấy file knowledge |
| E0232 | `with` tham chiếu knowledge không tồn tại |

## Tên, kiểu và luồng (E024x–E027x)

| Mã | Nghĩa |
|---|---|
| E0240 | Tên không tồn tại |
| E0241 | Khai báo trùng tên trong cùng phạm vi |
| E0242 | Trùng tên step trong một hàm |
| E0243 | Gán lại biến chưa khai báo, hoặc gán lại tham số, kết quả step, biến vòng lặp |
| E0244 | Đối số của step là biểu thức phức tạp mà chưa đặt tên, hoặc hai đối số trùng tên |
| E0250 | Sai kiểu |
| E0251 | Truy cập trường không tồn tại |
| E0252 | Bản ghi thiếu trường bắt buộc, thừa trường, hoặc một trường gán hai lần |
| E0253 | Gọi hàm không tồn tại hoặc sai số đối số |
| E0254 | `for` trên giá trị không phải danh sách |
| E0255 | Điều kiện không phải `bool` |
| E0260 | `match` không phủ hết mọi trường hợp |
| E0261 | Giá trị không thuộc enum |
| E0270 | Có đường đi trong hàm không kết thúc bằng `return` hoặc `fail` |

## Ví dụ (E029x)

| Mã | Nghĩa |
|---|---|
| E0290 | `input` thiếu tham số, thừa tham số, hoặc không phải bản ghi |
| E0291 | `given` cố định một step không tồn tại |
| E0292 | `path` có step không tồn tại |
| E0293 | Ví dụ không có `path` hoặc `fails`, hoặc có cả hai |
| E0294 | Step trong vòng lặp được `given` một giá trị đơn thay vì danh sách |
| E0295 | `fails` không phải chuỗi |

## Cảnh báo

| Mã | Nghĩa |
|---|---|
| W0262 | Một nhánh `match` bị lặp lại |
| W0263 | Nhánh `match` nằm sau `_`, không bao giờ chạy tới |
| W0271 | Code nằm sau `return` hoặc `fail`, không bao giờ chạy tới |
| W0272 | Biểu thức đứng riêng không có tác dụng |
| W0280 | Giá trị có thể là `null` mà chưa kiểm tra `!= null` trước khi dùng |
