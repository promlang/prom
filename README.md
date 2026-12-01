# Prom

**Cấu trúc là code, nội dung là ý định.**

Prom là một ngôn ngữ lập trình cho thời AI và Agent. Mỗi file `.prom` có một khung cấu trúc hình thức: module, kiểu, hàm, rẽ nhánh, input/output. Phần nội dung bên trong khung là các prompt viết bằng ngôn ngữ tự nhiên, ngôn ngữ nào cũng được.

```prom
fn handle(ticket: Ticket) -> Reply:

    step classify(ticket) -> Category using fast:
        Đọc ticket và xác định khách đang gặp vấn đề thuộc nhóm nào.

    match classify:
        billing -> return Billing.handle(ticket)
        bug     -> return Bugs.handle(ticket)
        other   -> return General.handle(ticket)
```

## Ý tưởng cốt lõi

- **Luồng điều khiển tất định.** AI chỉ trả về giá trị có kiểu. Việc chọn prompt nào chạy tiếp theo luôn do cấu trúc quyết định. Cùng input thì cùng đường đi.
- **Context nạp theo nhu cầu.** Mỗi `step` chạy trong context riêng, chỉ chứa prompt của nó, đối số của nó và tài liệu nó khai báo. Chương trình lớn đến đâu, context của mỗi bước vẫn nhỏ.
- **Keyword tiếng Anh, nội dung tự do.** Prompt viết bằng tiếng Việt, tiếng Anh, tiếng Nhật, hay trộn lẫn đều được.
- **Test đường đi, không test câu chữ.** `examples` kiểm tra input nào đi qua những prompt nào. `given` cố định output của AI để test tất định, không tốn tiền.
- **Trace và replay.** Mỗi lần chạy được ghi lại theo từng bước, và có thể phát lại chính xác mà không cần gọi AI.

## Trạng thái

Giai đoạn 1. Compiler và runtime đầu tiên viết bằng Rust, cho tới khi prom tự biên dịch được chính nó.

| Mốc | Nội dung |
|---|---|
| M0 | Đặc tả lõi ✓ |
| M1 | Parser, `prom check` ✓ |
| M2 | Runtime, `prom run` ← *tiếp theo* |
| M3 | Import, nạp context theo nhu cầu |
| M4 | Trace, replay |
| M5 | `prom test` |

## Dùng thử `prom check`

```sh
cargo build --release
./target/release/prom check examples/support/support.prom
```

```
Common  examples/support/common.prom
Billing  examples/support/billing.prom
  fn handle         ai            steps: assess, reply
Bugs  examples/support/bugs.prom
  fn handle         ai            steps: summarize
Support  examples/support/support.prom
  fn handle         ai            steps: classify, general  examples: 3 (2 offline)
ok: 0 errors, 0 warnings
```

`prom check` không gọi AI và không đọc nội dung prompt. Nó kiểm tra phần khung: tên và kiểu, import, provider, `match` có đủ nhánh không, mọi đường trong hàm có kết thúc bằng `return`/`fail` không, giá trị có thể `null` đã được kiểm tra chưa, và các `examples` có tham chiếu đúng step không. Danh sách mã lỗi ở [`spec/errors.md`](spec/errors.md).

## Cấu trúc thư mục

- [`spec/m0-core.md`](spec/m0-core.md): đặc tả lõi
- [`spec/cheatsheet.md`](spec/cheatsheet.md): bảng tra keyword nhanh
- [`spec/errors.md`](spec/errors.md): mã lỗi của `prom check`
- [`src/`](src/): compiler viết bằng Rust, không dùng thư viện ngoài
- [`tests/fixtures/errors/`](tests/fixtures/errors/): các file sai cố ý, mỗi file ghi trước mã lỗi phải bắt được
- [`examples/support/`](examples/support/): định tuyến ticket hỗ trợ, nhiều module, prompt nhiều ngôn ngữ
- [`examples/invoice/`](examples/invoice/): xử lý hóa đơn, trộn bước AI với kiểm tra tất định
