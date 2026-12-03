# P — Agent-friendly Discovery: müqavilə

Kod: `cli/crates/fullrepo-server/src/mcp.rs` (`INSTRUCTIONS`), `src/mcp/tools.rs` (alət təsvirləri və sxemləri).

## Məqsəd və sərhəd
AI `tools/list` və `initialize` cavabından başa düşməlidir: hansı alət nə üçündür, hansı məlumat haradan gəlir,
məhdudiyyətlər nələrdir. Yeni alət, discovery sistemi, skill registry, agent idarəetməsi **yoxdur**; alət istifadəsi
məcburi deyil, ardıcıllıq əmri verilmir. Alət adları, arqumentləri, cavabları və REST dəyişməyib.

## Nə dəyişdi
- **`instructions`**: məqsəd üzrə qruplaşdırılmış alət xəritəsi (hər 39 alət bir dəfə adlanır): icmal, axtarış, kod oxuma,
  əlaqələr, tarixçə, "son baxışdan bəri", qaydalar və review-lar, findings, docs/hesabatlar, task token, automation.
  Əvvəlki "X-i ilk çağır" əmrləri əvəzinə "options, not a required order". Ümumi faktlar bir dəfə: `repo` =
  `list_repositories`-dəki açar, `ref` default branch, limitdən böyük cavab kəsilir.
- **Təsvirlər**: əvvəlcə nə üçündür, sonra oxşar alətdən fərq (`read_file`↔`read_files`, `get_file_outline`↔`read_files symbol`,
  `get_dependencies`↔`find_references`↔`get_impact`, `get_changes_since`↔`compare`, `get_task_scope`↔`get_task`,
  `list_findings`/`list_docs`↔`search`), sonra məhdudiyyətlər. "Call this first" (`get_project_context`, `get_task_scope`),
  "Use it first, then …" (`get_repo_map`), "Use get_file_outline first" (`read_file`) çıxarıldı. Faktiki səhvlər düzəldi:
  `get_tree` bir səviyyədir, outline yalnız başlanğıc sətri verir, `list_commits` `branch` default `main` idi — sonradan düzəldildi: indi repozitoriyanın default branch-ıdır.
- **Parametr izahları**: `ref` (11 alət), `get_tree.path/offset`, `list_commits.branch/fromCommit`, `list_findings`
  filtrləri (vergüllə dəyərlər, `path/` qovluq, `blocking` mənası, `before` = `nextBefore`, `limit` default 50),
  `list_pulls.offset`, `search.limit` default-u, `read_doc.version`, `get_repo_stats` default dövrü (son 7 gün, ≤366).
  `repo`-ya hər alətdə izah əlavə olunmadı: `list_repositories` təsviri və `instructions` bunu deyir (~2.5 KB qənaət).

## Ölçü
`tools/list` (structured): 49 356 → 51 066 bayt (+3.5%, parametr izahları). Təsvirlərin cəmi 9 595 → 9 712 simvol;
ən uzun təsvir 686 → 577. `instructions` 1 646 → ~1 700 simvol.

## Testlər
`mcp::tools::tests::descriptions_map_every_tool_and_name_only_existing_ones`: hər alət `instructions`-da adlanır;
təsvirlərdə və `instructions`-da adı çəkilən hər alət mövcuddur (ad dəyişəndə köhnə istinad qalmır); təsvir ≤ 600 simvol;
`ref` parametrinin izahı var; `tools/list` < 52 000 bayt. Mövcud mətn yoxlamaları (`candidate`, `cannot close`,
`get_rules`, `cannot approve`, `get_task_scope`, `finish_task`, `get_repo_map`) saxlanılıb.
