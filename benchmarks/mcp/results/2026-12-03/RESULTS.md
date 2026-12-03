# O — MCP cavab ölçüləri: əvvəl / sonra (2026-12-03)

Harness: `cli/crates/fullrepo-server/tests/mcp_size_bench.rs` (`#[ignore]`, ~1 dəq):
`cargo test -p fullrepo-server --test mcp_size_bench -- --ignored --nocapture`. Data: FullRepo-nun server mənbəyi
(`cli/crates/fullrepo-server/src`, 3 commit: 82c2d1a, 105e517, N-dən sonrakı main). Bayt = agentin gördüyü MCP mətni
(`content[0].text`). Token sayılmır (FullRepo modeldən asılı token hesabı aparmır).

## Dəyişən alətlər (eyni arqumentlər)

| Alət | Arqumentlər | Əvvəl | Sonra | Səbəb |
|---|---|---|---|---|
| `list_commits` | default (3 commit) | 16 965 | 1 066 (−94%) | hər commit-in bütün ağac xəritəsi (`files`) default çıxarıldı (`includeFiles`) |
| `get_tree` | `path: src` (65 element) | 11 733 | 6 095 (−48%) | `url` (hash-dən törəyir), `repoKey`, null `blobHash` atıldı |
| `search` | `q: visible, type: code` | 10 338 | 9 578 (−7%) | hər nəticədə təkrarlanan `commit` |
| `search` | `q: impact, type: symbol` | 957 | 653 (−32%) | eyni |
| `get_dependencies` | `src/context.rs` | 13 511 | 12 407 (−8%) | simvollarda faylın öz `path`-ı |
| `get_commit` | `includeFiles: false` (yeni) | 5 694 | 381 (−93%) | ağac xəritəsi olmadan |
| `compare` | patch ilə, bütün delta | 262 144 (limitdə kəsilir) | eyni | default dəyişmədi |
| `compare` | patch ilə, `paths: [src/context.rs]` (yeni) | — | 39 034 (tam, kəsilmir) | yalnız lazım olan faylın diff-i |

Dəyişməyənlər: `read_file`, `get_file_outline`, `get_repo_map`, `find_references`, `get_impact`, `get_code_context`,
`get_changes_since`, `get_project_context`, `get_rules`, `list_branches`, `list_repositories` (artıq məlumat tapılmadı və ya
onsuz da limit/budget var).

## Batch oxuma (`read_files`, yeni)

| Ssenari | Çağırış | Bayt |
|---|---|---|
| 3 sətir aralığı, ayrıca `read_file` | 3 | 1 099 |
| eyni 3 aralıq, `read_files` | 1 | 1 505 |
| 3 simvol adla, `read_files` (`symbol`) | 1 | 1 520 |
| eyni 3 simvol, əvvəlki yol: `get_file_outline` + `read_file` hər fayl üçün | 6 | ≥ 2 643 (yalnız `context.rs` outline-ı) + aralıqlar |

`read_files` çağırış sayını azaldır və simvolu outline-sız oxuyur; hər element üçün hash qaytardığına (sonradan `knownHash`
üçün) görə eyni aralıqları ayrıca oxumaqdan baytca ~37% artıqdır. İlk versiyada mətn JSON idi (1 746 bayt); xam məzmun +
başlıq sətri formatına keçəndən sonra 1 505.

## Geriyə uyğunluq
REST cavabları dəyişmədi (testdə yoxlanır); `compare?paths` optional. MCP-də çıxarılan sahələr ya törəmədir (`url`), ya
təkrardır (`commit`, simvolun `path`-ı, `repoKey`), ya da parametrlə qaytarılır (`includeFiles`). `get_commit` default-u eyni qaldı.
