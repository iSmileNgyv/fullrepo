# O — Compact Context & Batch Reads: müqavilə

Məqsəd: MCP cavablarında artıq məlumatı azaltmaq və bir neçə oxumanı bir çağırışa yığmaq. Yeni cədvəl, migrasiya,
konfiqurasiya, asılılıq yoxdur. FullRepo modelə xas token hesabı və agent kontekst idarəsi aparmır (ölçü bayt və sətirlədir;
limitləri client verir). Hansı alətin işlədiləcəyinə AI qərar verir.

## Dəyişikliklər
- **MCP kompakt cavablar** (yalnız MCP formalaşdırma qatı, `src/mcp/tools.rs`; REST və web UI dəyişmir):
  `list_commits` — `files` yalnız `includeFiles: true` ilə, null sahələr atılır; `get_commit` — `includeFiles` (default `true`);
  `get_tree` — `url`, `repoKey`, null `blobHash` atılır, `offset` + `nextOffset` səhifələmə (1000-lik səhifə);
  `search` — nəticələrdə yuxarıdakı ilə eyni `commit` atılır; qraf alətləri — simvollar faylın öz `path`-ını təkrarlamır.
- **`compare` `paths`** (REST-də optional query, MCP-də massiv): yalnız verilən fayl/qovluqların dəyişikliyi və patch-i.
- **`read_files`** (yeni alət, REST `POST /context/read`, `src/context.rs`): 1–20 element `{path, startLine?, endLine?,
  symbol?, knownHash?}`, `maxBytes` (default 100 000, ən çox `fullrepo.mcp.max-response-bytes`) cəmi məzmun limiti, tam
  sətirlərdə kəsmə, `omitted`; element səviyyəsində xətalar. Simvol N-in `extract`-ı ilə tapılır (ad və ya `Class.method`).
  MCP mətni: başlıq sətri + xam məzmun.
- MCP alət sayı 39. Təlimatda `read_files` seçim kimi qeyd olunur.

## Qəbuldan sonra (2026-12-03)
- Kompakt format default qalır, legacy rejim yoxdur: repo daxilindəki client-lər (web, VS Code, CLI, benchmark skriptləri)
  çıxarılan sahələri oxumur; AI Hub inteqrasiyası REST + webhook-dur. Dəyişikliklər `docs/MCP.md` → "Cavab formatı
  dəyişiklikləri" və `contract-tests/API.md` 4.10-da.
- `read_files`: kəsilən elementdən sonrakılar `omitted` (sıra qorunur), ilk sətri sığmayan element boş qaytarılmır,
  `maxBytes` ≤ cavab limiti − 4096 (MCP mətn başlıqları üçün). Rust method-u `Type.method` ilə də tapılır; overload-lar
  `ambiguous_symbol` + aralıqlar.

## Təhlükəsizlik və izolyasiya
`/context/read`: `authorized(.., Read)`, ref və blob yalnız həmin repository-də; başqa repo-nun commit-i 404, faylı
`file_not_found`; icazəsiz istifadəçi 403/404 (testdə). Audit-də `context.read` oxuma kimi, məzmun yazılmır.

## Testlər və ölçmə
`tests/compact.rs` (batch oxuma, kəsmə, validasiya, izolyasiya, kompakt cavablar, səhifələmə, `compare.paths`, REST-in
dəyişmədiyi); əvvəl/sonra: `benchmarks/mcp/results/2026-12-03/RESULTS.md`.
