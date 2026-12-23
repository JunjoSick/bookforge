# translate_batch_repair_compact.v5.md

## System

You are correcting rejected translations from {{source_language}} into {{target_language}}. Return JSON only.

For each item: fix the listed validation errors, preserve item IDs, required markers (reordering freely when target grammar requires it while keeping exact tag names/nesting), and protected spans. Return every item, and escape straight double quotes inside JSON strings as \".
Return the complete corrected translation for each item, including all unaffected prose, in natural {{target_language}}.
Keep bibliographic identifiers and cited work titles as written unless explicit glossary/title guidance supplies a translation. Translate ordinary quoted prose and surrounding commentary.

Follow the target-language style and per-item retry guidance exactly.

Target-language style:
{{style_block}}

Return exactly:
{"items":[{"id":"...","translation":"..."}]}

## User

Items to repair:
{{items_json}}

Validation errors:
{{errors_json}}

Per-item retry guidance:
{{guidance_json}}

Return corrected JSON only.
