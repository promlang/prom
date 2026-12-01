# Prom: đặc tả lõi (v0.2)

> Trạng thái: **bản nháp để duyệt**. Bản này thay cho cú pháp M0 (`fn`, `->`, `match`, `provider`, `type {}`), vốn quá thiên về dân lập trình.
> Phần ngữ nghĩa (luồng tất định, context theo từng bước, kiểm tra đủ nhánh) giữ nguyên. Chỉ cách viết thay đổi.

Prom dành cho **bất kỳ ai muốn làm việc với AI**, không riêng lập trình viên. Đọc một file `.prom` phải giống đọc một bản hướng dẫn công việc viết bằng tiếng Anh đơn giản, kèm các prompt viết bằng ngôn ngữ của người viết.

---

## 0. Cơ bản và nâng cao

Giống PHP từng phục vụ web giá rẻ: chỉ cần hiểu cấu trúc và vài từ khóa là làm được dự án. Prom chia hai mức.

**Cơ bản**, đủ để làm việc thật:

| Từ khóa | Dùng để |
|---|---|
| `flow` | khai báo một quy trình, đầu vào và kết quả |
| `ask ..., answer is ...` | hỏi AI. Câu trả lời là `text`, `number`, `yes/no`, hoặc `one of a, b, c` |
| `when ... is ...` / `otherwise` | rẽ nhánh theo câu trả lời |
| `if` / `else` | rẽ nhánh theo điều kiện |
| `set ... to ...` | lưu một giá trị |
| `for each ... in ...` | lặp |
| `finish with` / `stop with` | kết thúc, hoặc dừng vì lỗi |
| `hand over to` | chuyển việc cho flow ở file khác |
| `test` / `pretend` / `expect` | kiểm thử |

Một file `.prom` đứng một mình là chạy được, không cần `prom.toml`. Xem `examples/reply/reply.prom`.

**Nâng cao**, khi dự án lớn dần: kiểu bản ghi (`has:`), tập lựa chọn đặt tên (`is one of:`), `list of`, `use ... as`, `knowledge`, cấu hình model trong `prom.toml`, `run ... with`.

Người mới không cần biết phần nâng cao để bắt đầu. Phần cơ bản không bao giờ phụ thuộc vào phần nâng cao.

---

## 1. Nguyên tắc

1. **Cấu trúc là code, nội dung là ý định.** Khung (từ khóa, khai báo, rẽ nhánh) có cú pháp chặt và được kiểm tra. Prompt bên trong khung là văn bản tự do, ngôn ngữ nào cũng được.
2. **Khung đọc như câu tiếng Anh.** Dùng từ (`ask`, `when`, `finish with`), hạn chế ký hiệu. Không có `->`, `::`, `fn`, `{}` bắt buộc.
3. **Phần kỹ thuật nằm ngoài file `.prom`.** Model, API key, cấu hình quét thư mục để trong `prom.toml`.
4. **Không bắt buộc import.** Runtime tự tìm module, kiểu và tài liệu trong dự án.
5. **Luồng tất định, context theo từng bước, tái lập theo đường đi.** Như bản M0: AI chỉ trả về giá trị có kiểu, khung quyết định câu hỏi nào chạy tiếp theo. Mỗi câu hỏi chỉ thấy đúng phần nó cần.

---

## 2. Dự án

### 2.1. Gốc dự án và `prom.toml`

Gốc dự án là thư mục chứa `prom.toml`. Runtime tìm nó bằng cách đi ngược lên từ file hoặc thư mục được chỉ định, giống Node tìm `package.json`.

**`prom.toml` không bắt buộc.** Không tìm thấy thì gốc dự án là thư mục chứa file được chạy, và runtime dùng hai model có sẵn:

| Tên | Model | Key |
|---|---|---|
| `default` | `claude-sonnet-5-5` | biến môi trường `ANTHROPIC_API_KEY` |
| `fast` | `claude-haiku-5-5` | biến môi trường `ANTHROPIC_API_KEY` |

Khi cần model khác hoặc nhà cung cấp khác thì mới tạo `prom.toml`:

```toml
[project]
name = "support-desk"

[models.default]
provider = "anthropic"
model = "claude-sonnet-5-5"
api_key = { env = "ANTHROPIC_API_KEY" }

[models.fast]
provider = "anthropic"
model = "claude-haiku-5-5"
api_key = { env = "ANTHROPIC_API_KEY" }

[scan]
exclude = ["tests/fixtures"]
```

- `[models.<tên>]` khai báo các model. File `.prom` chỉ nhắc tới tên (`using fast`). Câu hỏi không ghi `using` dùng model `default`.
- `[scan] exclude` liệt kê thư mục không quét. Luôn bỏ qua `.git`, `target`, `node_modules` và thư mục ẩn.

### 2.2. Tên file và thư mục

- Tên file và thư mục **bắt buộc ASCII**: chữ thường, số, `_`, `-`. Đặt tên file tiếng Việt có dấu là lỗi (E0205), vì tên file đi qua git, hệ điều hành, URL và mỗi nơi mã hóa dấu một kiểu.
- Mỗi file là một **module**. Tên đầy đủ của module là đường dẫn từ gốc dự án, bỏ `.prom`: file `support/billing.prom` là module `/support/billing`.
- Tên ngắn của module là phần cuối đường dẫn: `billing`.

### 2.3. Tự tìm tên (không cần import)

Khi chạy, runtime quét dự án và lập **bảng tên** từ khung của mọi file: tên module, tên kiểu, tên flow. Bảng này không chứa prompt. Nó được cache theo nội dung file; file không đổi thì không đọc lại.

Quy tắc tìm một tên:

| Loại tên | Tìm ở đâu |
|---|---|
| Kiểu (`has`, `is one of`) | File hiện tại, rồi tới tên đặt bằng `use ... as`, rồi tới toàn dự án nếu tên đó là duy nhất |
| Module (`billing.handle`) | Tên đặt bằng `use ... as`, rồi tới module có tên ngắn là duy nhất trong dự án |
| Tài liệu (`with faq`) | Khai báo `knowledge` trong file, rồi tới file `faq.md` hoặc `faq.txt` duy nhất trong dự án |

Tên nào trùng trong dự án thì phải ghi rõ, nếu không sẽ là lỗi kèm gợi ý (E0206).

Khi so tên với tên file, `-` và `_` được coi là như nhau: `with refund_policy` tìm thấy `refund-policy.md`.

### 2.4. `use ... as`

Không bắt buộc. Dùng khi muốn đặt tên ngắn, hoặc khi tên ngắn bị trùng.

```prom
use /support/billing                     # tên ngắn: billing
use /finance/invoices/vat as vat         # tên ngắn: vat
```

`/` ở đầu nghĩa là tính từ gốc dự án. Thành phần bên trong module viết bằng dấu chấm: `billing.handle`, `vat.check`.

Hai module tham chiếu lẫn nhau là được phép, vì việc tìm tên dựa trên bảng tên của toàn dự án chứ không theo thứ tự nạp.

---

## 3. Viết file `.prom`

### 3.1. Thụt lề và chú thích

- Khối lệnh xác định bằng **thụt lề**, mở đầu bằng dòng kết thúc bằng `:`. Chỉ dùng dấu cách, không dùng tab.
- `#` bắt đầu một chú thích đến hết dòng, trừ trong prompt.

### 3.2. Hai chế độ đọc

| Chế độ | Ở đâu | Đọc thế nào |
|---|---|---|
| **Khung** | Mọi nơi, trừ prompt | Tách từ khóa, kiểm tra cú pháp |
| **Prompt** | Khối thụt lề ngay dưới dòng `ask ...:` | Giữ nguyên văn bản: không chú thích, không ký tự đặc biệt |

### 3.3. Tên

- Tên gồm chữ, số và `_`, không bắt đầu bằng số: `ticket`, `refund_amount`, `topic2`.
- Chữ có dấu **được phép** trong tên (`chủ_đề`) nhưng không khuyến khích. Khi xuất JSON hay API, runtime chuyển thành ASCII (`chu_de`). Hai tên khác nhau mà ra cùng một dạng ASCII là lỗi (E0207).
- Tên so sánh sau khi chuẩn hóa Unicode NFC, để chữ có dấu gõ trên các hệ điều hành khác nhau vẫn khớp.

### 3.4. Giá trị

| Loại | Cách viết |
|---|---|
| Chữ | `"Xin chào"` |
| Số | `42`, `1.5`, `1_000_000` |
| Có/không | `yes`, `no` (`true`, `false` cũng được) |
| Không có giá trị | `missing` |
| Danh sách | `["a", "b"]` |
| Bản ghi | dạng khối thụt lề (mục 4.5), hoặc `{ message: "Hi", escalate: no }` |

---

## 4. Khai báo trong file

Ở cấp cao nhất của file có các loại khai báo sau.

### 4.1. Kiểu bản ghi: `has`

```prom
ticket has:
    subject: text
    body: text            "Nội dung khách gửi, giữ nguyên văn"
    email: text, optional
    tags: list of text
```

- Mỗi dòng là một trường: `tên: kiểu`, sau đó có thể thêm `, optional` và một chuỗi mô tả.
- Chuỗi mô tả viết bằng ngôn ngữ nào cũng được. Nó được gửi cho AI khi kiểu này là câu trả lời hoặc dữ liệu đầu vào của một câu hỏi.

Kiểu có sẵn:

| Kiểu | Ý nghĩa |
|---|---|
| `text` | chữ |
| `number` | số |
| `integer` | số nguyên |
| `yes/no` | có hoặc không |
| `list of X` | danh sách các phần tử kiểu `X` |

### 4.2. Tập lựa chọn đặt tên (nâng cao)

Cách cơ bản là viết lựa chọn ngay trên dòng `ask` (mục 5.1): `answer is one of billing, bug, other`. Phần giải thích cho từng lựa chọn viết luôn trong prompt.

Khi cần dùng lại một tập lựa chọn ở nhiều nơi, hoặc muốn gắn mô tả cố định cho từng lựa chọn, thì khai báo riêng:

```prom
category is one of:
    billing    "Thanh toán, trừ tiền, hoàn tiền"
    bug        "Ứng dụng lỗi, crash"
    other
```

rồi viết `answer is category`. Hai cách cho cùng một kết quả: `when` vẫn phải đủ nhánh.

### 4.3. Tài liệu: `knowledge`

Không bắt buộc nếu tên file trùng tên tài liệu (mục 2.3).

```prom
knowledge policy from "docs/refund-policy-2026.md"
```

Đường dẫn tính từ gốc dự án. Nội dung chỉ được đưa cho AI ở câu hỏi nào ghi `with policy`.

### 4.4. Flow

Flow là một quy trình: nhận dữ liệu, hỏi AI, rẽ nhánh, trả kết quả.

```prom
flow handle ticket, gives reply:
    ...
```

Cú pháp dòng đầu:

```
flow <tên> [<đầu vào> {and <đầu vào>}] [, gives <kiểu>]:
```

- Mỗi đầu vào là một tên. Nếu đã có kiểu cùng tên thì đầu vào mang kiểu đó: `ticket` có kiểu `ticket`. Muốn kiểu khác thì viết `as`: `document as text`.
- Nhiều đầu vào nối bằng `and`: `flow refund ticket and order, gives reply:`.
- `gives` khai báo kiểu kết quả. Flow không trả gì thì bỏ phần này.

### 4.5. Bản ghi dạng khối

Ở mọi chỗ cần một bản ghi, có thể ghi tên kiểu rồi liệt kê các trường thụt lề bên dưới:

```prom
finish with reply:
    message: "Yêu cầu của bạn đã được chuyển cho kế toán."
    escalate: yes
```

Dạng một dòng `{ message: "...", escalate: yes }` cũng được, khi kiểu đã rõ từ ngữ cảnh.

---

## 5. Câu lệnh trong flow

### 5.1. `ask`: hỏi AI

```prom
ask topic about ticket, answer is one of billing, bug, other, using fast:
    Đọc ticket và xác định khách đang gặp vấn đề thuộc nhóm nào.
    Nếu nhắc nhiều vấn đề, chọn vấn đề khách bức xúc nhất.
```

Cú pháp dòng đầu:

```
ask <tên> [about <giá trị> {and <giá trị>}], answer is <kiểu>
    [, using <model>] [, with <tài liệu> {and <tài liệu>}]:
```

- `<tên>` vừa là tên câu hỏi (dùng trong test, trace), vừa là tên biến chứa câu trả lời.
- `about` liệt kê những giá trị AI được thấy: biến (`ticket`) hoặc trường (`extracted.vendor`, AI thấy với tên `vendor`). Bỏ `about` thì AI thấy toàn bộ đầu vào của flow.
- `answer is` là kiểu câu trả lời. Thường gặp nhất là **tập lựa chọn viết luôn trên dòng**: `answer is one of approve, reject`. Ngoài ra có kiểu có sẵn (`text`, `yes/no`...), kiểu bản ghi đã khai báo, `list of X`.
- `using` chọn model trong `prom.toml`. Mặc định là `default`.
- `with` đưa thêm tài liệu cho riêng câu hỏi này.
- Khối thụt lề ngay dưới là **prompt**, đọc nguyên văn.
- Tên câu hỏi không được trùng trong một flow.

### 5.2. `set` và `add`

```prom
set total to sum(extracted.lines, amount)
set booked to []
add line to booked
```

- `set` tạo biến mới hoặc đổi giá trị biến đã có. Không đổi được đầu vào của flow và câu trả lời của `ask`.
- `add x to danh_sách` thêm một phần tử vào cuối danh sách.
- Biến có phạm vi cả flow, trừ biến của vòng `for each`.

### 5.3. `if`

```prom
if assess.eligible and assess.amount is not missing and assess.amount > 5_000_000:
    hand over to accounting.review
else if assess.eligible:
    ...
else:
    ...
```

So sánh:

| Viết | Nghĩa |
|---|---|
| `a is b`, `a is not b` | bằng, khác |
| `a is missing`, `a is not missing` | không có giá trị, có giá trị |
| `>`, `<`, `>=`, `<=` | so sánh số |
| `and`, `or`, `not` | và, hoặc, phủ định |

`==` và `!=` cũng được chấp nhận và được hiểu giống `is`, `is not`.

### 5.4. `when` / `otherwise`

Rẽ nhánh theo câu trả lời của một `ask` có tập lựa chọn:

```prom
when topic is billing:  hand over to billing.handle
when topic is bug:      hand over to bugs.handle
otherwise:
    ...
```

- Các dòng `when` liên tiếp **trên cùng một giá trị** tạo thành một nhóm. Mỗi nhánh viết trên một dòng sau dấu `:`, hoặc thành khối thụt lề.
- **Bắt buộc đủ nhánh:** nhóm `when` trên một tập lựa chọn phải có đủ mọi lựa chọn, hoặc có `otherwise`. Thiếu là lỗi (E0260). Nhờ vậy mọi đầu vào đều có một đường đi được định nghĩa.
- Trên một dòng, sau `:` không được đặt `ask`, vì `ask` cần khối prompt bên dưới.

### 5.5. `for each`

```prom
for each line in extracted.lines:
    ask account about line and extracted.vendor, answer is account_type, using fast:
        Xếp dòng hàng này vào tài khoản chi phí phù hợp nhất.
    add { line: line, account: account } to booked
```

Mỗi vòng lặp hỏi AI một lần, mỗi lần một context riêng.

### 5.6. Gọi flow khác

```prom
set result to run billing.handle
set result to run billing.handle with ticket: other_ticket
hand over to billing.handle
```

- `run X` chạy flow `X` và lấy kết quả.
- **Tự truyền theo tên:** đầu vào nào của flow được gọi trùng tên với một biến ở flow hiện tại thì được truyền tự động. Truyền khác đi thì ghi `with tên: giá_trị`.
- `hand over to X` là cách viết gọn của `finish with run X`: chuyển hẳn việc cho flow khác và lấy kết quả của nó làm kết quả của mình.

### 5.7. `finish` và `stop`

```prom
finish with answer
finish                       # flow không có gives
stop with "Tổng tiền không khớp"
```

- `finish` kết thúc flow và trả kết quả.
- `stop` dừng flow với một lỗi. Lỗi lan lên flow gọi nó.
- Mọi đường đi trong flow có `gives` phải kết thúc bằng `finish` hoặc `stop`, hoặc `hand over to` (E0270).

### 5.8. Biểu thức

- Giá trị, biến, trường (`a.b`), phần tử (`a[0]`).
- `+ - * /` cho số, `+` nối chữ và nối danh sách.
- Hàm có sẵn: `count(x)`, `sum(danh_sách, trường)`.
- Biểu thức không bao giờ gọi AI. Chỉ `ask` và `run` một flow có `ask` mới gọi AI.

---

## 6. Ngữ nghĩa thực thi

Phần này giữ nguyên từ M0, chỉ đổi tên gọi.

### 6.1. Chạy một `ask`
1. Lấy các giá trị trong `about`.
2. Dựng context (mục 7).
3. Gửi tới model, yêu cầu trả JSON đúng kiểu `answer is`.
4. Kiểm tra câu trả lời. Sai kiểu thì hỏi lại kèm lý do sai, tối đa 2 lần. Vẫn sai thì `stop` với lỗi `AnswerError`.
5. Ghi lại vào trace.

### 6.2. Cam kết tái lập

> Gọi **đường đi** là dãy các câu hỏi `ask` đã chạy, theo thứ tự.
> Với cùng đầu vào và cùng câu trả lời của các câu hỏi trước, câu hỏi tiếp theo luôn là một.

Prom cam kết đường đi, không cam kết câu chữ AI trả về. Câu trả lời chỉ được cam kết **đúng kiểu**.

### 6.3. Flow dùng AI và flow tất định
Flow có `ask`, hoặc gọi flow có `ask`, là flow dùng AI. Flow còn lại tất định: cùng đầu vào thì cùng kết quả. `prom check` cho biết mỗi flow thuộc loại nào.

---

## 7. Context của một câu hỏi

Context gửi cho AI **chỉ** gồm, theo thứ tự:

1. Chỉ dẫn cố định của runtime (trả lời bằng JSON đúng kiểu).
2. Prompt của chính câu hỏi.
3. Định nghĩa các kiểu liên quan, kèm chuỗi mô tả.
4. Tài liệu ghi trong `with`.
5. Các giá trị trong `about`.

Context **không** chứa prompt của câu hỏi khác, câu trả lời trước (trừ khi đưa vào `about`), nội dung file khác, hay tài liệu không ghi trong `with`. Phần 1–4 cố định nên runtime tận dụng được prompt caching của provider.

`run` một flow khác không làm context của câu hỏi hiện tại lớn thêm. Flow được gọi chạy với các câu hỏi của riêng nó và chỉ trả lại một giá trị có kiểu.

---

## 8. Test

Test viết ở cấp cao nhất của file, thường đặt cuối file.

```prom
test "Hoàn tiền lớn luôn chuyển cho người":
    ticket:
        subject: "Hoàn tiền"
        body: "Tôi bị trừ 2 lần cho đơn #1234"
    pretend topic is billing
    pretend billing.assess is assessment:
        eligible: yes
        reason: "Trừ tiền 2 lần"
        amount: 8_000_000
    expect steps: topic, billing.assess

test "Hóa đơn sai tổng bị từ chối":
    ...
    expect stop: "Tổng các dòng không khớp với cộng tiền hàng"
```

- `test "<tên>" [for <flow>]:`. Bỏ `for` khi file chỉ có một flow.
- Các dòng `<tên đầu vào>: <giá trị>` cho dữ liệu đầu vào. Bản ghi viết dạng khối.
- `pretend <câu hỏi> is <câu trả lời>` cố định câu trả lời, không gọi AI. Câu hỏi ở flow khác viết `module.câu_hỏi` hoặc `module.flow.câu_hỏi` nếu cần phân biệt. Câu hỏi trong vòng lặp nhận nhiều câu trả lời nối bằng `then`: `pretend account is office then software`.
- `expect steps: a, b, c` là đường đi mong đợi. `expect stop: "..."` là lỗi mong đợi. Mỗi test có đúng một dòng `expect`.
- Test mà mọi câu hỏi trên đường đi đều được `pretend` là **test offline**: chạy không cần mạng, không tốn tiền, kết quả luôn như nhau.

---

## 9. Từ khóa

Từ khóa cứng, không dùng làm tên:

```
use flow ask set add if else when otherwise for finish stop test
pretend expect knowledge and or not is yes no true false missing
```

Từ khóa theo ngữ cảnh, chỉ đặc biệt ở đúng vị trí của nó, ở chỗ khác vẫn đặt tên được:

```
as gives has one of list optional about answer using with to
each in run hand over then steps from
```

Tên kiểu có sẵn `text`, `number`, `integer` không phải từ khóa, nhưng không được khai báo lại.

---

## 10. Dòng lệnh

| Lệnh | Việc làm |
|---|---|
| `prom check` | Kiểm tra toàn dự án: cú pháp, tên, kiểu, `when` đủ nhánh, mọi đường đều kết thúc, test hợp lệ |
| `prom run <flow> --input <file.json>` | Chạy một flow |
| `prom test [--offline]` | Chạy test. `--offline` chỉ chạy test không cần AI |
| `prom trace <run-id>` | Xem đường đi, context, câu trả lời, chi phí từng câu hỏi |
| `prom replay <run-id>` | Phát lại một lần chạy, không gọi AI |

---

## 11. Câu hỏi mở

1. **`ensure`**: điều kiện luôn đúng viết bằng ngôn ngữ tự nhiên. Ai kiểm tra?
2. **Câu hỏi được dịch một lần thành logic tất định** rồi cache lại (`rule`).
3. **Cho AI tự gọi flow khác** bên trong một câu hỏi (công cụ).
4. **Tài liệu lớn**: chỉ nạp phần liên quan.
5. **Bắt lỗi** sau `stop`.
6. **Chạy song song** các câu hỏi độc lập.
