# S4 regression fixtures

`s4-2.10-first20s.jsonl` is a real, local hardware capture excerpt recorded on
2026-12-11, firmware `IV40210`, USB `04d8:000a`. It retains the header and records
with host offsets up to 20 seconds from the recreated
`captures/s4-first.jsonl`. Serial bytes, ordering, and timestamps are unchanged;
JSON whitespace was normalized. The source remains `hardware_unverified`.

The excerpt intentionally has no End record. Import must mark it interrupted,
not extend its clock to the original full workout duration. Its last timestamp
is 19,987,353 microseconds. Independently counted frame contents give 5 `SS`,
5 `SE`, 19 distance replies, and a 12-unit increase in the distance register.
The candidate mapping interprets that increase as 12 metres. This tests decoder
and replay regression; it does not validate physical units, rowing technique,
or the monitor's stroke timing against an external reference.

Full captures, databases, and derived exports remain in ignored `captures/`.
