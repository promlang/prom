# Prom: bảng tra keyword (M0)

Tra nhanh. Định nghĩa đầy đủ ở [`m0-core.md`](m0-core.md).

> **Quy tắc vàng:** keyword và khung cấu trúc dùng tiếng Anh, cố định. Khối prompt (sau `step ...:`) và chuỗi mô tả viết bằng ngôn ngữ nào cũng được.

## Khai báo cấp file

| Keyword | Công dụng | Cú pháp |
|---|---|---|
| `module` | Tên module, dòng đầu file, mỗi file một module | `module Support` |
| `use` | Import thư viện chuẩn | `use prom.aiProvider` |
| `use … from` | Import module khác (chỉ đọc khung, không nạp prompt) | `use Billing from "./billing.prom"` |
| `provider` | Khai báo nhà cung cấp AI | `provider fast = prom.aiProvider.anthropic({ model: "…", apiKey: env("…") })` |
| | Bí danh tới provider khác | `provider default = Common.main` |
| `type` | Kiểu bản ghi, trường có thể kèm mô tả | `type Ticket { subject: string, body: string "Nguyên văn" }` |
| `enum` | Tập giá trị hữu hạn, giá trị có thể kèm mô tả | `enum Category { billing "Thanh toán", bug, other }` |
| `knowledge` | Khai báo tài liệu, chỉ nạp khi step ghi `with` | `knowledge faq = file("./faq.md")` |
| `fn` | Hàm, bắt buộc có kiểu tham số và kiểu trả về | `fn handle(ticket: Ticket) -> Reply:` |

## Câu lệnh trong hàm

| Keyword | Công dụng | Cú pháp |
|---|---|---|
| `step` | Bước AI. Kết quả gán vào biến cùng tên | `step classify(ticket) -> Category:` + khối prompt |
| `using` | Chọn provider cho step (mặc định: `default` của module) | `step x(a) -> T using fast:` |
| `with` | Nạp knowledge vào context của step | `step x(a) -> T with faq, policy:` |
| `let` | Khai báo biến (tất định) | `let total = sum(lines, "amount")` |
| *(gán lại)* | Gán lại biến đã khai báo bằng `let` | `total = total + 1` |
| `if` / `else` | Rẽ nhánh theo điều kiện tất định | `if total > 1_000_000:` … `else:` … |
| `match` | Rẽ nhánh theo giá trị, phải phủ đủ mọi giá trị enum hoặc có `_` | `match classify:` |
| `->` *(trong match)* | Nhánh một dòng | `billing -> return Billing.handle(ticket)` |
| `_` | Nhánh mặc định của `match` | `_ -> fail "Không hỗ trợ"` |
| `for … in` | Lặp. Step bên trong chạy mỗi vòng một context riêng | `for line in invoice.lines:` |
| `return` | Trả về giá trị | `return reply` |
| `fail` | Dừng hàm với lỗi | `fail "Tổng tiền không khớp"` |

## Test: `examples`

| Keyword | Công dụng | Cú pháp |
|---|---|---|
| `examples` | Khối test, đặt cuối thân hàm | `examples:` |
| `"tên"` | Một ví dụ | `"Khách bị trừ tiền 2 lần":` |
| `input` | Đối số đầu vào | `input: { ticket: { subject: "…", body: "…" } }` |
| `given` | Cố định output của step, không gọi AI. Step trong vòng lặp dùng danh sách | `given: { classify: billing, Billing.handle.assess: { … } }` |
| `path` | Đường đi mong đợi | `path: classify > Billing.handle.assess` |
| `fails` | Mong đợi hàm `fail` với thông báo này | `fails: "Tổng tiền không khớp"` |

## Kiểu dữ liệu

| Kiểu | Ý nghĩa | Ví dụ |
|---|---|---|
| `string` | Chuỗi | `"xin chào"` |
| `int` | Số nguyên | `42`, `1_000_000` |
| `number` | Số thực | `1.5` |
| `bool` | Đúng/sai | `true`, `false` |
| `[T]` | Danh sách | `[1, 2, 3]` |
| `T?` | Có thể `null` | `email: string?` |
| `{ … }` | Literal bản ghi, kiểu lấy theo ngữ cảnh | `{ message: "…", escalate: true }` |

## Toán tử và hàm có sẵn

| Nhóm | Ký hiệu |
|---|---|
| Số học | `+ - * /` (`+` cũng nối danh sách) |
| So sánh | `== != < <= > >=` (`null` chỉ dùng với `==`, `!=`) |
| Logic | `and or not` (ngắn mạch) |
| Truy cập | `a.b`, `a[0]`, `Module.name` |
| Hàm có sẵn | `len(x)`, `sum(list, "field")`, `env("NAME")`, `file("./path")` |
| Chú thích | `# …` (chỉ trong phần cấu trúc, không có tác dụng trong khối prompt) |

## Keyword theo ngữ cảnh

`examples`, `input`, `given`, `path`, `fails` chỉ đặc biệt khi nằm trong khối `examples` (và `examples:` ở đầu dòng trong thân hàm). Ở chỗ khác chúng là tên bình thường.

## Keyword giữ chỗ (chưa định nghĩa)

| Keyword | Hướng dự kiến |
|---|---|
| `ensure` | Bất biến bằng ngôn ngữ tự nhiên |
| `rule` | Bước được AI dịch một lần thành logic tất định rồi cache lại |
| `state` | Trạng thái dùng chung giữa các bước, khai báo tường minh |
| `tools` | Cho AI trong step gọi hàm khác (chỉ thấy chữ ký) |
| `serve` | Biến hàm thành HTTP endpoint |

## Dòng lệnh

| Lệnh | Mốc | Việc làm |
|---|---|---|
| `prom check <file>` | M1 | Kiểm tra cú pháp, kiểu, `match` đủ nhánh, mọi đường đều `return`/`fail` |
| `prom run <file> --input <json>` | M2 | Chạy hàm |
| `prom trace <run-id>` | M4 | Xem đường đi, context, output, chi phí từng step |
| `prom replay <run-id>` | M4 | Phát lại một lần chạy, không gọi AI |
| `prom test [--offline]` | M5 | Chạy `examples`. `--offline` chỉ chạy ví dụ đã `given` đủ |

## Khung mẫu

```prom
module MyFlow

use prom.aiProvider

provider default = prom.aiProvider.anthropic({
    model: "claude-sonnet-5-5",
    apiKey: env("ANTHROPIC_API_KEY")
})

type Input { text: string }
enum Kind { a, b }

fn run(input: Input) -> string:

    step decide(input) -> Kind:
        <prompt viết bằng ngôn ngữ bất kỳ>

    match decide:
        a -> return "A"
        b -> return "B"

    examples:
        "định tuyến a":
            input: { input: { text: "…" } }
            given: { decide: a }
            path: decide
```
