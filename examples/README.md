# Examples

Each example solves one everyday task, has offline tests (`prom test <path> --offline`), and is checked in CI. Browse them with their code at [promlang.dev/examples](https://promlang.dev/examples/).

- [`reply/`](reply/): reply to a customer message as a question, a complaint, or spam; one file, basic keywords, Vietnamese prompts.
- [`shop/`](shop/): answer customers from your own price list (`with prices` reads `prices.md`).
- [`email-triage/`](email-triage/): sort an email into urgent, needs reply, newsletter, or spam, and draft a reply only when one is needed.
- [`invoice-check/`](invoice-check/): read a pasted invoice's vendor, date and total, and flag totals over your approval limit; one advanced feature, a record type.
- [`moderation/`](moderation/): publish a comment, pass it to a moderator, or remove it with a short reason; `moderation-vi.prom` is the same flow with Vietnamese prompts.
- [`faq-bot/`](faq-bot/): answer from `faq.md` with `with faq`, and hand over to a colleague when the FAQ has no answer.
- [`invoice/`](invoice/): read a VAT invoice line by line; AI extraction mixed with fixed checks of the totals (advanced).
- [`review/`](review/): ask three questions about a message at the same time with `together` (advanced).
- [`support/`](support/): route support tickets across several files, with prompts in more than one language (advanced).
