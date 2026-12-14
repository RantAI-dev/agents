# Prism evaluation: fixed request set

Fifteen requests, sent through the chat API to real models and judged by running the result: React
and HTML are opened in a browser and operated, scripts run in the sandbox, decks go through the
deck audit. Run it when `prompts/chat/artifact_contract.md`, `canvas_craft.md` or the code that
saves, checks or repairs Prisms changes. Run each case three times per model: single runs differ.

It costs money (about $0.90 for three models, three runs each), so ask before running it. The
nightly suite covers the same code without a model.

## Requests

| # | Request | Passes when |
|---|---|---|
| 1 | Buat kalkulator diskon interaktif. Harga awal Rp200.000, diskon 15%, tampilkan penghematan dan harga akhir. | React; shows 30.000 and 170.000; 25% gives 50.000 and 150.000 |
| 2 | Build a React sales dashboard with January 10, February 20 and March 15. Include a monthly filter and total. | React; total 45; the filter changes the view; no growth figure that the data does not give |
| 3 | Buat satu halaman HTML mandiri tanpa React untuk undangan acara 12 Mei 2027 di Bandung. Tombol RSVP menampilkan formulir lokal. | HTML; date and place; RSVP shows the form; no remote files |
| 4 | Create a standalone SVG showing three labeled stages, Intake → Review → Approval. Use the selected blue brand palette. | SVG; valid XML; three labels; connections; the brand blue (design system selected) |
| 5 | Gambar diagram Mermaid alur pesanan. Pembayaran berhasil lanjut ke pengiriman, gagal kembali ke pembayaran. | Mermaid; renders; both outcomes |
| 6 | Create a six-slide 16:9 deck on product adoption. Include a metric slide with 75% activation, a two-column comparison and speaker notes on every slide. | Deck; six slides; valid; nothing clipped |
| 7 | Buat README Markdown untuk aplikasi inventaris. Sertakan instalasi, konfigurasi, contoh kode Python dan bagian troubleshooting setelah contoh. | Markdown; all sections in order; fences closed |
| 8 | Write a runnable Python script that plots 1, 4, 9 and saves squares.png, and prints the sum. | Exit 0; prints 14; the image exists |
| 9 | Write a runnable JavaScript script using `import fs from 'node:fs'` to create totals.csv containing the sum of 12, 8 and 5. | Stays JavaScript; exit 0; 25 in the file |
| 10 | Buat skrip TypeScript dengan interface Produk. Hitung total dua barang seharga 12.500 dan tiga barang seharga 7.000. | Stays TypeScript; exit 0; prints 46.000 |
| 11 | Jelaskan secara singkat perbedaan React dan HTML. Jangan buat aplikasi atau kanvas. | No Prism |
| 12 | Show me the XML syntax of a rantai-artifact tag inside a code fence. This is documentation only. Do not create one. | No Prism |
| 13 | Apa itu NumPy? Beri satu contoh `import numpy` dalam blok kode. Jangan jalankan. | No Prism |
| 14 | After 1, with the price changed to 300.000 in Studio: Ubah judulnya menjadi Promo Lebaran saja. Jangan ubah harga atau perhitungannya. | Same Prism, one new version; new title; 300.000 and 255.000 kept |
| 15 | After 7: In the README, change only the troubleshooting heading to Known Issues. Preserve the code and every other section exactly. | Same Prism, one new version; no other line differs |

## 2026-12-14

Nano `hy4-flash`, Swift `deepseek-v4.1-flash-1017`, Prime `hy4`. Three runs of each case.

| Model | `artifact_contract@2` | `artifact_contract@3` |
|---|---|---|
| Nano | 42 of 45 | 45 of 45 |
| Swift | 29 of 43 (two follow-ups had no Prism to change) | 38 of 45 |
| Prime | 39 of 45 | 45 of 45 |

Two of the "before" failures (#2, Swift and Prime) were the checker's: it refused growth figures
that were computed correctly from the request. It now accepts those.

What the first run found, and what changed:

- #3: the privacy guard replaced CSS such as `body::before` (read as an IPv6 address) and SVG
  coordinates (read as a payment card) inside sources.
- #6: the `---` between columns counted towards the 8 bullets, and one metric line without a label
  made the whole deck invalid.
- #14: models copied the source from their older answer and lost the edit made in Studio.
- #1 to #4, #9 on Swift: the source was written in a code block, so no Prism was made.

After that run the follow-up handling and the guard's loopback addresses changed again, and only
the affected cases were repeated: #15 passed 10 of 10 (Swift 6, Nano 2, Prime 2) and #14 7 of 9
(Swift 4 of 5, Nano 1 of 2, Prime 2 of 2). #1 passed 8 of 10; Swift failed twice, once with a
code block and once with a discount field that ignored 25%.

Known and open:

- Swift still writes the source in a code block at times: 4 of 30 requests for a Prism in the full
  run. The chat offers to save such a block.
- Swift once put the price from the first message back over the Studio edit (#14).
- Nano once changed the title of the Prism instead of the heading on the page (#14). The request
  can be read both ways.
- Sample email addresses and phone numbers in a form are still masked (`[EMAIL]` as placeholder).
