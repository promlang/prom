# Prom

**Cấu trúc là code, nội dung là ý định.**

Prom là ngôn ngữ để làm việc với AI, dành cho bất kỳ ai muốn học, không riêng lập trình viên. Mỗi file `.prom` có một khung cấu trúc hình thức: module, kiểu, hàm, rẽ nhánh, input/output. Phần nội dung bên trong khung là các prompt viết bằng ngôn ngữ tự nhiên, ngôn ngữ nào cũng được.

```prom
flow handle ticket, gives reply:

    ask topic, answer is category, using fast:
        Đọc ticket và xác định khách đang gặp vấn đề thuộc nhóm nào.

    when topic is billing:  hand over to billing.handle
    when topic is bug:      hand over to bugs.handle
    otherwise:              hand over to general.handle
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
| M0 | Đặc tả lõi ✓ (v0.2: cú pháp bằng từ ngữ, cho mọi người) |
| M1 | Parser, `prom check` ✓ |
| M2 | Runtime, `prom run` ← *tiếp theo* |
| M3 | Nạp context theo nhu cầu, cache bảng tên |
| M4 | Trace, replay |
| M5 | `prom test` |

## Dùng thử `prom check`

```sh
cargo build --release
./target/release/prom check examples/reply/reply.prom    # một file, không cần cấu hình
./target/release/prom check examples/support             # cả dự án
```

```
project examples/support (prom.toml)
/billing
  flow handle       ai     asks: assess, response
/bugs
  flow handle       ai     asks: summary
/support
  flow handle       ai     asks: topic, faq_reply  tests: 3 (2 offline)
ok: 0 errors, 0 warnings
```

`prom check` không gọi AI và không đọc nội dung prompt. Nó kiểm tra phần khung: tên và kiểu, module và tài liệu có tìm thấy không, `when` có xử lý đủ mọi câu trả lời không, mọi đường trong flow có kết thúc không, giá trị có thể trống đã được kiểm tra chưa, và các test có nhắc đúng câu hỏi không. Danh sách mã lỗi ở [`spec/errors.md`](spec/errors.md).

## Cấu trúc thư mục

- [`spec/core.md`](spec/core.md): đặc tả lõi (v0.2)
- [`spec/cheatsheet.md`](spec/cheatsheet.md): bảng tra keyword nhanh
- [`spec/errors.md`](spec/errors.md): mã lỗi của `prom check`
- [`src/`](src/): compiler viết bằng Rust
- [`tests/fixtures/errors/`](tests/fixtures/errors/): các file sai cố ý, mỗi file ghi trước mã lỗi phải bắt được
- [`examples/reply/`](examples/reply/): trả lời tin nhắn khách, một file, chỉ dùng từ khóa cơ bản
- [`examples/support/`](examples/support/): định tuyến ticket hỗ trợ, nhiều module, prompt nhiều ngôn ngữ
- [`examples/invoice/`](examples/invoice/): xử lý hóa đơn, trộn bước AI với kiểm tra tất định
