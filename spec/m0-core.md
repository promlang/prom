# Prom — Đặc tả lõi (M0)

> Trạng thái: **bản nháp để duyệt**. Mọi thứ trong tài liệu này là đề xuất, chưa có code.
> Phạm vi: khung cú pháp, ngữ nghĩa `step`/`match`, mô hình context, `examples`.

---

## 1. Nguyên tắc nền tảng

1. **Cấu trúc là code, nội dung là ý định.** Khung của file (keyword, khai báo, luồng điều khiển) có cú pháp hình thức và được parser tất định đọc. Nội dung prompt bên trong khung là văn bản tự do, viết bằng bất kỳ ngôn ngữ tự nhiên nào.
2. **Keyword cố định bằng tiếng Anh.** Nội dung prompt không bị ràng buộc ngôn ngữ.
3. **Luồng điều khiển luôn tất định.** AI chỉ trả về *giá trị có kiểu*. Việc chọn prompt nào chạy tiếp theo luôn do cấu trúc quyết định, không bao giờ do AI.
4. **Context nạp theo nhu cầu.** Mỗi `step` chạy trong một context riêng, chỉ chứa đúng những gì nó cần. Không có lịch sử hội thoại dùng chung.
5. **Tái lập theo đường đi.** Prom cam kết: *cùng input và cùng output của các bước trước thì bước tiếp theo luôn là cùng một prompt.* Prom không cam kết câu chữ AI trả về.

---

## 2. Từ vựng

### 2.1. File
- Phần mở rộng `.prom`, mã hóa UTF-8.
- Khối được xác định bằng **thụt lề** (giống Python). Chỉ dùng dấu cách, không dùng tab. Độ thụt lề phải nhất quán trong một khối.

### 2.2. Hai chế độ đọc
Parser đọc file theo hai chế độ:

| Chế độ | Ở đâu | Đọc như thế nào |
|---|---|---|
| **Cấu trúc** | Mọi nơi, trừ khối prompt | Tách token, kiểm tra cú pháp |
| **Prompt** | Khối thụt lề ngay sau header `step ...:` | Giữ nguyên văn bản, không tách token, không có chú thích, không có ký tự đặc biệt |

Một khối prompt kéo dài từ dòng đầu tiên thụt sâu hơn header cho đến dòng đầu tiên thụt nông bằng hoặc nông hơn header. Dòng trống nằm giữa khối vẫn thuộc về khối. Phần thụt lề chung ở đầu mỗi dòng được cắt bỏ.

### 2.3. Chú thích
- `#` đến hết dòng, **chỉ trong chế độ cấu trúc**.
- Trong khối prompt, `#` là văn bản bình thường (ví dụ tiêu đề markdown).

### 2.4. Định danh
- `[A-Za-z_][A-Za-z0-9_]*`, chỉ dùng ASCII.
- Lý do: định danh trở thành khóa JSON, tên trong trace, đường dẫn trong `path`, và tên endpoint sau này (`prom serve`). Dùng ASCII để tương thích với các hệ thống khác. Phần nội dung đã tự do ngôn ngữ rồi.

### 2.5. Literal
- Chuỗi: `"..."` với escape `\" \\ \n \t`.
- Số: `42`, `-3`, `1.5`, `1_000_000`.
- `true`, `false`, `null`.
- Danh sách: `[a, b, c]`.
- Bản ghi: `{ key: value, ... }`. Khóa là định danh, không cần ngoặc kép.

### 2.6. Keyword dành riêng

Keyword cứng, không dùng làm tên được:
```
module use from provider type enum knowledge fn step using with
let if else match for in return fail true false null and or not
```

Keyword theo ngữ cảnh. Chúng chỉ có nghĩa đặc biệt khi đứng đầu dòng và theo sau là dấu `:`, ở những vị trí sau. Ở mọi chỗ khác chúng là tên bình thường, ví dụ `fn run(input: Input)` vẫn hợp lệ.
```
examples                   # đầu một dòng trong thân hàm
input given path fails     # bên trong một ví dụ của khối examples
```

Giữ chỗ cho sau này, chưa định nghĩa:
```
ensure rule state tools serve
```

---

## 3. Cấu trúc một file

```
file        := module_decl { top_decl }
module_decl := "module" Ident
top_decl    := use_decl | provider_decl | type_decl | enum_decl
             | knowledge_decl | fn_decl
```

Mỗi file là đúng một module, và dòng `module` phải đứng đầu file (sau các dòng chú thích nếu có).

### 3.1. `use`: import

```prom
use prom.aiProvider                     # thư viện chuẩn
use Billing from "./billing.prom"       # module khác trong dự án
```

- Đường dẫn tính tương đối từ file hiện tại.
- Sau khi import, tham chiếu bằng tên có tiền tố module: `Billing.refund(...)`, `Billing.Refund`.
- Không cho phép import vòng tròn (M0). Kiểu hoặc provider mà nhiều module cùng cần thì tách ra một module chung (xem `examples/support/common.prom`).
- **Import chỉ đọc khung, không nạp prompt.** Xem mục 6.

### 3.2. `provider`: nhà cung cấp AI

```prom
provider default = prom.aiProvider.anthropic({
    model: "claude-sonnet-5-5",
    apiKey: env("ANTHROPIC_API_KEY")
})

provider fast = prom.aiProvider.anthropic({
    model: "claude-haiku-5-5",
    apiKey: env("ANTHROPIC_API_KEY")
})
```

- `env("NAME")` đọc biến môi trường lúc chạy.
- Provider khai báo trong một module có thể được module khác dùng qua tên có tiền tố (`Common.fast`).
- Một provider có thể là **bí danh** của provider khác: `provider default = Common.main`.
- Step không ghi `using` thì dùng provider tên `default` **của chính module chứa step đó**. Không có thì `prom check` báo lỗi. Quy tắc này chỉ tra trong module hiện tại, không bao giờ tra ngược lên module gọi, để đọc một file là biết step nào dùng model nào.

### 3.3. `type`: kiểu bản ghi

```prom
type Ticket {
    subject: string
    body: string     "Nội dung khách gửi, nguyên văn"
    email: string?
}
```

- Mỗi trường có dạng `tên: Kiểu`, có thể kèm **chuỗi mô tả** ở cuối.
- Các trường phân cách bằng xuống dòng hoặc dấu phẩy. Quy tắc này áp dụng cho cả `enum`.
- Chuỗi mô tả là **nội dung**, viết bằng ngôn ngữ nào cũng được. Nó được gửi cho AI khi kiểu này xuất hiện làm input hoặc output của một `step`.

Kiểu có sẵn:

| Kiểu | Ý nghĩa |
|---|---|
| `string` | chuỗi |
| `int` | số nguyên |
| `number` | số thực |
| `bool` | đúng/sai |
| `[T]` | danh sách phần tử kiểu `T` |
| `T?` | có thể là `null` |

### 3.4. `enum`: tập giá trị hữu hạn

```prom
enum Category {
    billing   "Thanh toán, hóa đơn, hoàn tiền"
    bug       "Ứng dụng lỗi, không hoạt động đúng"
    other
}
```

- Mô tả của từng giá trị là tùy chọn, tự do ngôn ngữ, và được gửi cho AI khi enum là output.
- Enum là kiểu nên dùng làm output của các bước quyết định đường đi (mục 5.4).

### 3.5. `knowledge`: tài liệu nạp theo nhu cầu

```prom
knowledge refundPolicy = file("./refund-policy.md")
```

- Chỉ là khai báo. Nội dung **không** được đọc vào context nào cả, trừ khi một `step` ghi `with refundPolicy`.

### 3.6. `fn`: hàm

```prom
fn handle(ticket: Ticket) -> Reply:
    <câu lệnh>...
    examples:
        ...
```

- Tham số và kiểu trả về là bắt buộc.
- Thân hàm là chuỗi câu lệnh (mục 4). Khối `examples` (mục 7), nếu có, phải nằm cuối thân hàm.
- Hàm có chứa `step`, trực tiếp hoặc qua các hàm nó gọi, được gọi là **hàm AI**. Hàm không chứa `step` là **hàm tất định**. `prom check` tự suy ra tính chất này và hiển thị nó. Lý do: chỉ cần nhìn là biết hàm nào tái lập tuyệt đối.

---

## 4. Câu lệnh trong thân hàm

```
stmt := step_stmt | let_stmt | assign_stmt | if_stmt | match_stmt
      | for_stmt | return_stmt | fail_stmt | call_stmt
```

### 4.1. `step`: bước AI

```prom
step classify(ticket) -> Category using fast with refundPolicy:
    Đọc ticket và xác định khách đang hỏi về vấn đề gì.
    Nếu không chắc chắn, chọn "other".
```

Cú pháp header:
```
"step" Ident "(" [ expr { "," expr } ] ")" "->" Type
    [ "using" provider_ref ]
    [ "with"  knowledge_ref { "," knowledge_ref } ]
    ":"
```

- Sau header là **khối prompt** (chế độ đọc prompt, mục 2.2).
- Kết quả của step được gán vào biến cùng tên (`classify` ở ví dụ trên). Biến này dùng được trong các câu lệnh phía sau.
- Tên step phải duy nhất trong một hàm.
- Đối số là biểu thức. Nếu đối số là một biến thì tên biến được dùng làm tên đối số khi gửi cho AI. Nếu là biểu thức phức tạp thì đặt tên bằng `name = expr`, ví dụ `step x(total = a + b) -> ...`.
- **Không có nội suy chuỗi trong prompt.** Các đối số được runtime đưa vào context dưới dạng giá trị có tên và có kiểu (mục 6.2). Prompt chỉ cần nhắc đến chúng bằng lời.

### 4.2. `let` và gán lại

```prom
let total = sum(lines, "amount")
let booked = []
for line in lines:
    booked = booked + [line]     # gán lại biến đã khai báo
```

- `let` khai báo biến mới. Khai báo trùng tên trong cùng phạm vi là lỗi.
- `name = expr` gán lại một biến đã khai báo bằng `let`. Biến tạo ra từ `step` hoặc tham số hàm thì **không** gán lại được.
- Phạm vi: biến khai báo trong khối (`if`, `match`, `for`) chỉ sống trong khối đó. Gán lại một biến của khối ngoài thì có hiệu lực ở khối ngoài.

### 4.3. `if` / `else`

```prom
if invoice.total != computed:
    fail "Tổng tiền không khớp"
else:
    ...
```

Điều kiện là biểu thức tất định, kiểu `bool`.

### 4.4. `match`: rẽ nhánh theo giá trị

```prom
match classify:
    billing -> return Billing.handle(ticket)
    bug     -> return Bugs.handle(ticket)
    other:
        step general(ticket) -> Reply:
            Trả lời ngắn gọn, lịch sự.
        return general
```

- Mỗi nhánh có dạng `Pattern -> câu_lệnh` (một dòng) hoặc `Pattern:` + khối.
- Pattern là một giá trị enum, một literal, hoặc `_` (mọi giá trị còn lại).
- **Bắt buộc đầy đủ:** `match` trên enum phải phủ hết các giá trị, hoặc có `_`. `prom check` báo lỗi nếu thiếu. Nhờ vậy mọi input đều có một đường đi được định nghĩa.

### 4.5. `for`

```prom
for line in invoice.lines:
    if line.amount < 0:
        fail "Dòng hóa đơn có số tiền âm"
```

Lặp tất định. Bên trong vòng lặp có thể có `step`. Khi đó mỗi lần lặp là một lần gọi step riêng, mỗi lần một context riêng.

### 4.6. `return` và `fail`

```prom
return reply
fail "Không đọc được hóa đơn"
```

- `fail` dừng hàm với một lỗi. Lỗi lan lên hàm gọi (M0 chưa có cơ chế bắt lỗi).
- `prom check` kiểm tra mọi đường đi trong hàm đều kết thúc bằng `return` hoặc `fail`.

### 4.7. Biểu thức

M0 chỉ cần một tập biểu thức nhỏ, hoàn toàn tất định:

- Literal, biến, truy cập trường `a.b`, chỉ số `a[0]`
- Số học `+ - * /`, so sánh `== != < <= > >=`, logic `and or not`
- Gọi hàm: `f(x)`, `Module.f(x)`
- Hàm có sẵn tối thiểu: `len`, `sum`, `env`, `file`
- Tùy chọn của `prom.aiProvider.anthropic({...})`: `model` (bắt buộc, string), `apiKey` (string), `baseUrl` (string), `maxTokens` (int), `temperature` (number).
- `and`, `or` đánh giá ngắn mạch (bên phải chỉ được tính khi cần).
- `null` chỉ dùng được với `==` và `!=`. Dùng `<`, `+`... với `null` là lỗi lúc chạy. `prom check` cảnh báo khi toán hạng có kiểu `T?` mà chưa được kiểm tra `!= null` ở trước trong cùng biểu thức hoặc điều kiện bao ngoài.
- Literal bản ghi và danh sách lấy kiểu từ ngữ cảnh: kiểu trả về của hàm khi dùng với `return`, hoặc kiểu của biến khi dùng để gán. `return { message: "...", escalate: true }` được kiểm tra theo kiểu trả về của hàm.

Biểu thức **không bao giờ** gọi AI. Chỉ `step`, hoặc lời gọi tới một hàm AI, mới gọi AI.

---

## 5. Ngữ nghĩa thực thi

### 5.1. Thực thi một hàm
Câu lệnh chạy tuần tự từ trên xuống. `if`, `match`, `for` quyết định câu lệnh nào chạy tiếp, dựa hoàn toàn vào giá trị hiện có.

### 5.2. Thực thi một `step`
1. Tính giá trị các đối số.
2. Dựng context cho step (mục 6.2).
3. Gửi tới provider. Yêu cầu output là JSON theo schema suy ra từ kiểu output.
4. Kiểm tra output theo kiểu:
   - Hợp lệ thì gán vào biến tên step.
   - Không hợp lệ thì gửi lại kèm thông báo lỗi kiểm tra, tối đa **2** lần (cấu hình được).
   - Vẫn không hợp lệ thì `fail` với lỗi `StepOutputError`.
5. Ghi một bản ghi trace (mục 8).

### 5.3. Cam kết tái lập (định nghĩa chính thức)

> Gọi **đường đi** của một lần chạy là dãy các step đã thực thi, theo thứ tự.
> Với cùng input và cùng output của các step trước đó, step tiếp theo được chọn luôn là một.

Hệ quả:
- Phần tất định (biểu thức, `if`, `match`, `for`, đọc file) tái lập tuyệt đối.
- Output của step chỉ được cam kết **đúng kiểu**, không cam kết đúng từng chữ.
- Có bản ghi output của các step thì phát lại được toàn bộ lần chạy một cách chính xác (mục 8).

### 5.4. Khuyến nghị thiết kế
- Bước dùng để quyết định đường đi nên trả về **enum** hoặc `bool`, vì không gian output nhỏ thì dễ kiểm soát và dễ test.
- Nếu rẽ nhánh được bằng dữ liệu có sẵn (`ticket.amount > 1_000_000`) thì dùng `if`, không dùng step.

---

## 6. Mô hình context

### 6.1. Nạp module
Khi chạy, runtime đọc **khung** của mọi module trong đồ thị import: tên, kiểu, chữ ký hàm, khai báo provider và knowledge. Khối prompt chỉ được lưu dưới dạng vị trí trong file. Văn bản prompt không đi vào context AI nào cho tới khi step đó thực sự chạy.

### 6.2. Context của một step
Context gửi cho AI **chỉ** gồm các phần sau, theo đúng thứ tự:

1. **Chỉ dẫn hệ thống của runtime** (cố định, do prom định nghĩa): vai trò, yêu cầu trả JSON theo schema.
2. **Văn bản prompt** của chính step đó.
3. **Định nghĩa các kiểu liên quan**: kiểu của đối số và kiểu output, kèm chuỗi mô tả của trường và của giá trị enum.
4. **Knowledge** được khai báo trong `with`, nếu có.
5. **Giá trị đối số**: tên, kiểu, giá trị JSON.

Context **không** chứa:
- Prompt của các step khác, kể cả step trong cùng hàm.
- Lịch sử hay output của các step trước, trừ khi được truyền vào làm đối số.
- Nội dung các module khác.
- Knowledge không được ghi trong `with`.

Phần 1–4 cố định với mỗi step, chỉ phần 5 thay đổi theo input. Thứ tự này giúp runtime tận dụng prompt caching của provider.

### 6.3. Gọi hàm ở module khác
`Billing.handle(ticket)` không làm context của hàm gọi lớn thêm. Hàm được gọi chạy với các step của riêng nó, mỗi step một context riêng. Bên gọi chỉ nhận lại **giá trị trả về có kiểu**.

---

## 7. `examples`: kiểm tra đường đi

```prom
examples:
    "Khách bị trừ tiền 2 lần":
        input: { ticket: { subject: "Trừ tiền 2 lần", body: "..." } }
        path: classify > Billing.handle.assess

    "Định tuyến bug, không gọi AI":
        input: { ticket: { subject: "x", body: "y" } }
        given: { classify: bug }
        path: classify > Bugs.handle.summarize

    "Hóa đơn sai tổng":
        input: { invoice: { ... } }
        fails: "Tổng tiền không khớp"
```

- `input`: đối số của hàm, dạng literal.
- `path`: dãy step mong đợi, nối bằng `>`. Step ở hàm khác viết đầy đủ `Module.fn.step`. Step trong vòng lặp được ghi mỗi lần lặp một lần.
- `given`: **cố định output** của các step chỉ định, nên không gọi AI cho những step đó. Dùng `given` để test riêng phần định tuyến tất định, chạy nhanh, miễn phí và luôn ổn định.
  - Khóa là đường dẫn step, viết giống trong `path`: `classify` cho step của hàm đang test, `Billing.handle.assess` cho step ở hàm khác.
  - Step nằm trong vòng lặp thì giá trị là **danh sách**, mỗi phần tử dùng cho một lần lặp theo thứ tự. Danh sách ngắn hơn số lần lặp là lỗi test.
  - Giá trị trong `given` được kiểm tra theo kiểu output của step, giống như output thật của AI.
  - Example nào có **mọi** step đã chạy đều được `given` thì gọi là example tất định. `prom test --offline` chỉ chạy loại này.
- `fails`: thay cho `path`, mong đợi hàm `fail` với thông báo tương ứng.
- `prom test` chạy mọi example. Example nào có step không được `given` thì sẽ gọi AI thật.

---

## 8. Trace và replay (định nghĩa trước, hiện thực ở M4)

Mỗi lần chạy sinh một trace. Mỗi step đã chạy có một bản ghi gồm:

| Trường | Nội dung |
|---|---|
| `path` | `Module.fn.step` (kèm chỉ số vòng lặp nếu có) |
| `provider`, `model` | provider và model đã dùng |
| `args` | giá trị đối số |
| `contextHash` | hash của phần context cố định (1–4) |
| `output` | output đã kiểm tra hợp lệ |
| `attempts` | số lần gửi |
| `tokens`, `cost`, `durationMs` | chi phí và thời gian |

**Replay**: chạy lại chương trình nhưng thay mỗi step bằng `output` đã ghi, không gọi AI. Theo mục 5.3, kết quả trùng khớp hoàn toàn với lần chạy gốc. Nếu phần tất định của code đã thay đổi khiến đường đi lệch khỏi trace, replay dừng và chỉ ra step đầu tiên bị lệch.

---

## 9. Dòng lệnh (giai đoạn 1)

| Lệnh | Mốc | Việc làm |
|---|---|---|
| `prom check <file>` | M1 | Parse và kiểm tra: cú pháp, kiểu, `match` đầy đủ, mọi đường đều `return`/`fail`, import |
| `prom run <file> [--fn name] --input <json>` | M2 | Chạy hàm (mặc định là hàm đầu tiên của module) |
| `prom trace <run-id>` | M4 | Xem trace: đường đi, context, output, chi phí từng step |
| `prom replay <run-id>` | M4 | Phát lại một lần chạy |
| `prom test [path]` | M5 | Chạy `examples` |

---

## 10. Câu hỏi mở (chưa quyết định)

1. **`ensure`**: bất biến viết bằng ngôn ngữ tự nhiên. Ai kiểm tra? Nếu dùng AI để kiểm tra thì bản thân việc kiểm tra cũng không tất định.
2. **`rule`**: một loại bước được AI dịch **một lần** thành logic tất định rồi cache lại. Có liên quan tới câu hỏi "có dist hay không".
3. **`state`**: trạng thái dùng chung nhiều bước, khai báo tường minh.
4. **`tools`**: cho phép AI *trong* một step tự gọi hàm khác. Nó chỉ thấy chữ ký, và mỗi lời gọi mở một context mới.
5. **Knowledge lớn**: nạp từng phần (`with policy.section(...)`) hoặc truy xuất theo mức độ liên quan.
6. **Bắt lỗi**: cú pháp kiểu `try`/`recover` cho `fail`.
7. **Bất đồng bộ / song song**: chạy nhiều step độc lập cùng lúc.
