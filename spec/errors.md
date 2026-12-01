# Mã lỗi của `prom check`

`E` là lỗi: `prom check` thoát với mã 1. `W` là cảnh báo: chương trình vẫn hợp lệ nhưng có chỗ nên xem lại.
Thông báo in ra bằng tiếng Anh để dễ tra cứu. Mỗi thông báo kèm gợi ý cách sửa.

## Viết chữ (E00xx)

| Mã | Nghĩa |
|---|---|
| E0001 | Ký tự không dùng được trong phần khung (ví dụ `!` đứng một mình, dùng `not` hoặc `is not`) |
| E0003 | Dùng tab để thụt lề, chỉ dùng dấu cách |
| E0004 | Thụt lề không khớp với khối nào bên ngoài |
| E0005 | Số quá lớn |
| E0006 | Chuỗi chưa đóng ngoặc kép |
| E0007 | Ký tự đặc biệt sau `\` không hợp lệ trong chuỗi (chỉ có `\" \\ \n \t`) |

## Cú pháp (E01xx)

| Mã | Nghĩa |
|---|---|
| E0100 | Gặp thứ không mong đợi ở vị trí này |
| E0102 | Dùng từ khóa làm tên, ví dụ `ask stop` |
| E0103 | Thụt lề ở cấp cao nhất của file |
| E0104 | Đường dẫn module trong `use` không bắt đầu bằng `/` |
| E0107 | `test`, `pretend`, `expect` hoặc `flow` đặt bên trong một flow |
| E0108 | `ask` viết ngay sau dấu `:` trên cùng một dòng |
| E0109 | `ask` không có prompt bên dưới |
| E0110 | Một test có nhiều hơn một dòng `expect` |
| E0112 | So sánh nối tiếp như `a < b < c` |
| E0113 | `otherwise` hoặc `else` không đi sau `when` hoặc `if` |
| E0114 | `ask`, `set`, `when`... đặt ngoài flow |
| E0115 | `one of` dùng ở chỗ khác ngoài `answer is` |
| E0116 | `when` không kiểm tra một cái tên |

## Dự án và khai báo (E02xx)

| Mã | Nghĩa |
|---|---|
| E0200 | Không đọc được file |
| E0201 | `use` trỏ tới module không có trong dự án |
| E0204 | Hai `use` cùng đặt một tên |
| E0205 | Tên file hoặc thư mục không phải chữ thường ASCII (a-z, 0-9, `_`, `-`) |
| E0206 | Tên có ở nhiều file, cần ghi rõ file nào |
| E0207 | Hai tên trở thành giống nhau khi bỏ dấu (`chủ_đề` và `chu_de`) |
| E0209 | `prom.toml` viết sai |
| E0210 | Khai báo trùng tên trong một file, hoặc trùng tên kiểu có sẵn |
| E0211 | Kiểu không tồn tại, hoặc đầu vào của flow không có kiểu |
| E0212 | Trùng tên trường hoặc trùng lựa chọn |
| E0213 | Tập lựa chọn rỗng |
| E0224 | Model trong `using` không có trong `prom.toml` hoặc danh sách có sẵn |
| E0231 | Không tìm thấy file của `knowledge` |
| E0232 | `with` nhắc tới tài liệu không tồn tại |

## Tên, kiểu và luồng (E024x–E027x)

| Mã | Nghĩa |
|---|---|
| E0240 | Tên không tồn tại |
| E0241 | Tên đã được dùng trong flow |
| E0242 | Hai `ask` cùng tên trong một flow |
| E0243 | Đổi giá trị của đầu vào, câu trả lời `ask`, hay biến vòng lặp; hoặc `add` vào danh sách chưa tạo |
| E0244 | `about` nhận thứ không phải tên, hoặc hai giá trị cùng tên |
| E0250 | Sai kiểu |
| E0251 | Trường không tồn tại |
| E0252 | Bản ghi thiếu trường bắt buộc, thừa trường, hoặc một trường gán hai lần |
| E0253 | Gọi flow hoặc hàm không tồn tại, hoặc thiếu đầu vào |
| E0254 | `for each` trên thứ không phải danh sách |
| E0255 | Điều kiện không phải yes/no |
| E0260 | `when` thiếu câu trả lời mà không có `otherwise` |
| E0261 | Giá trị trong `when` không phải một câu trả lời có thể có |
| E0270 | Có đường đi trong flow không kết thúc bằng `finish`, `stop` hay `hand over to` |
| E0271 | `finish` thiếu giá trị khi flow có `gives`, hoặc có giá trị khi flow không có `gives` |

## Test (E029x)

| Mã | Nghĩa |
|---|---|
| E0290 | Test thiếu đầu vào, hoặc có đầu vào flow không nhận |
| E0291 | `pretend` một câu hỏi không tồn tại |
| E0292 | `expect steps` có câu hỏi không tồn tại |
| E0293 | Test không có dòng `expect` |
| E0294 | Câu hỏi chỉ hỏi một lần nhưng `pretend` nhiều câu trả lời |
| E0295 | `expect stop` không phải chuỗi |
| E0296 | Không xác định được test dành cho flow nào |

## Cảnh báo

| Mã | Nghĩa |
|---|---|
| W0262 | Một câu trả lời được xử lý hai lần trong `when` |
| W0271 | Dòng nằm sau `finish` hoặc `stop`, không bao giờ chạy tới |
| W0272 | Dòng không làm gì |
| W0280 | Giá trị có thể trống mà chưa kiểm tra `is not missing` trước khi dùng |
