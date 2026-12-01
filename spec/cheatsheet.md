# Prom: bảng tra nhanh (v0.2)

Định nghĩa đầy đủ ở [`core.md`](core.md).

> Khung viết bằng từ khóa tiếng Anh. Prompt (khối dưới `ask ...:`) và chuỗi mô tả viết bằng ngôn ngữ nào cũng được.

## Dự án

| Thứ | Ở đâu |
|---|---|
| Model, API key | `prom.toml`, mục `[models.<tên>]` |
| Module | mỗi file `.prom`, tên là đường dẫn từ gốc dự án: `/support/billing` |
| Tên file, thư mục | chỉ ASCII: chữ thường, số, `_`, `-` |
| Import | không bắt buộc, tên được tự tìm trong dự án |

## Khai báo

| Viết | Nghĩa |
|---|---|
| `use /support/billing` | đặt tên ngắn `billing` cho module (không bắt buộc) |
| `use /finance/vat as vat` | đặt tên ngắn tùy ý |
| `ticket has:` + các trường | kiểu bản ghi |
| `email: text, optional "mô tả"` | một trường: kiểu, có thể trống, mô tả cho AI |
| `category is one of:` + các lựa chọn | tập lựa chọn đặt tên, dùng lại nhiều nơi (nâng cao) |
| `knowledge policy from "docs/policy.md"` | tài liệu (không bắt buộc nếu tên trùng tên file) |
| `flow handle ticket, gives reply:` | một quy trình |
| `flow refund ticket and order, gives reply:` | nhiều đầu vào |
| `flow process document as text, gives result:` | đầu vào có kiểu khác tên |

## Câu lệnh trong flow

| Viết | Nghĩa |
|---|---|
| `ask topic, answer is one of a, b, c:` + prompt | hỏi AI chọn một trong các lựa chọn, câu trả lời vào biến `topic` |
| `ask note, answer is text:` + prompt | hỏi AI, trả lời bằng chữ |
| `ask x about ticket and order, answer is T:` | chỉ cho AI thấy `ticket` và `order` |
| `..., using fast` | dùng model `fast` trong `prom.toml` |
| `..., with policy and faq` | đưa thêm tài liệu cho câu hỏi này |
| `set total to sum(lines, amount)` | gán biến |
| `add item to booked` | thêm vào cuối danh sách |
| `if ...:` / `else if ...:` / `else:` | rẽ nhánh theo điều kiện |
| `when topic is billing: ...` | rẽ nhánh theo câu trả lời, phải đủ nhánh hoặc có `otherwise` |
| `otherwise:` | các trường hợp còn lại |
| `for each line in invoice.lines:` | lặp |
| `set r to run billing.handle` | chạy flow khác, tự truyền đầu vào cùng tên |
| `run billing.handle with ticket: t` | truyền đầu vào khác tên |
| `hand over to billing.handle` | chuyển hẳn cho flow khác, lấy kết quả của nó |
| `finish with reply` | kết thúc, trả kết quả |
| `stop with "Lý do"` | dừng với lỗi |

## Điều kiện

| Viết | Nghĩa |
|---|---|
| `a is b`, `a is not b` | bằng, khác (`==`, `!=` cũng được) |
| `a is missing`, `a is not missing` | trống, không trống |
| `> < >= <=` | so sánh số |
| `and or not` | và, hoặc, phủ định |

## Kiểu và giá trị

| Kiểu | Giá trị |
|---|---|
| `text` | `"Xin chào"` |
| `number`, `integer` | `1.5`, `42`, `1_000_000` |
| `yes/no` | `yes`, `no` |
| `list of X` | `["a", "b"]` |
| trống | `missing` |
| bản ghi | khối thụt lề dưới tên kiểu, hoặc `{ a: 1, b: "x" }` |

## Test

| Viết | Nghĩa |
|---|---|
| `test "tên":` | một test (thêm `for <flow>` nếu file có nhiều flow) |
| `ticket:` + các trường | dữ liệu đầu vào |
| `pretend topic is billing` | cố định câu trả lời, không gọi AI |
| `pretend billing.assess is assessment:` + các trường | cố định câu trả lời ở module khác |
| `pretend account is office then software` | câu hỏi trong vòng lặp, mỗi vòng một câu trả lời |
| `expect steps: topic, billing.assess` | đường đi mong đợi |
| `expect stop: "Lý do"` | lỗi mong đợi |

## Dòng lệnh

| Lệnh | Việc làm |
|---|---|
| `prom check` | kiểm tra cả dự án |
| `prom run <flow> --input <file.json>` | chạy một flow |
| `prom test [--offline]` | chạy test |
| `prom trace <run-id>` | xem từng bước của một lần chạy |
| `prom replay <run-id>` | phát lại một lần chạy, không gọi AI |

## Khung mẫu

```prom
flow review request as text, gives text:

    ask verdict, answer is one of approve, reject:
        <prompt viết bằng ngôn ngữ bất kỳ>

    when verdict is approve:  finish with "Đã duyệt"
    when verdict is reject:   finish with "Từ chối"


test "duyệt (offline)":
    request: "..."
    pretend verdict is approve
    expect steps: verdict
```
