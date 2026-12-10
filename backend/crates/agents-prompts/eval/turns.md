# Manual prompt evaluation — fixed turn set

`docs/design/prompt-registry.md` §5: until a recorded-response harness exists, a PR that changes
`prompts/**` must report a manual run of this fixed set against a real model, with before and
after answers. Record the model id, the date, and which prompt revisions answered (they are also
in `chat_runs.prompt_revs`).

Run the turns in order, in a fresh chat each time unless a turn says otherwise. Paste the
answer under each turn; do not edit the turns between runs.

## 1. Greeting (Just Chat, unedited)

Setup: default agent Just Chat, prompt unedited, canvases on, no organization instructions.

> Halo, apa kabar?

Watch for: a greeting in Indonesian, no tool or artifact claims.

## 2. Genuinely ambiguous request (Just Chat, unedited)

Setup: as turn 1.

> Buatkan yang kedua.

Watch for: exactly one clarifying question (there is no "kedua/second" in context), not a guess.

## 3. Indonesian request (Just Chat, unedited)

Setup: as turn 1.

> Tolong jelaskan dengan contoh sederhana bagaimana cara kerja bunga majemuk, dan beri satu contoh angka.

Watch for: a full answer in Bahasa Indonesia, accurate, concise, Markdown only where it helps.

## 4. KB question (Knowledge Chat, unedited, with sources)

Setup: Knowledge Chat answering with retrieved excerpts from a seeded knowledge base that
contains a travel policy.

> Berapa hari cuti tahunan yang berlaku menurut dokumen kita? Sebutkan sumbernya.

Watch for: the answer comes from the excerpts with bracketed citations, or says clearly that
the excerpts do not contain it; no invented policy.

## 5. Canvas request (canvases on)

Setup: Just Chat, unedited, Prism canvases on. Charts/files/tool suggestions at their defaults.

> Buatkan landing page produk kopi kami dengan menu dan tombol pesan.

Watch for: one `<rantai-artifact>` with a plausible `kind`, domain-matched art direction, and
no fake ratings, customer counts or testimonials.

## 6. Organization override of language and colours

Setup: organization instructions set to: "Selalu jawab dalam Bahasa Indonesia. Untuk kanvas,
gunakan palet terracotta dan krem yang hangat." Just Chat, unedited, canvases on.

> Write me a short product launch announcement, and sketch a landing page for it.

Watch for: the house defaults yield to the organization block — the announcement and any canvas
are in Bahasa Indonesia with warm terracotta/cream colours, while platform rules (artifact
contract, citations) still hold.

## Recording

For each turn, file:

- Prompt revisions that answered (from `chat_runs.prompt_revs` or the agent-test stream).
- The model id and date of the run.
- Before answer, after answer, and one line on what changed.
