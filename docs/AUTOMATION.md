# FullRepo Automation

Avtomatlaşdırma (automation) repozitoriya üçün təkrarlanan və ya hadisəyə bağlı işdir: səhər təhlili, PR açılanda review,
həftəlik hesabat, sənədlərin aktuallığı, dövri təhlükəsizlik və performans baxışı. **FullRepo işi özü icra etmir.** Server
cədvəli idarə edir, növbədə `run` yaradır və kontekst hazırlayır; işi xarici agent (AI) götürür, icra edir və nəticəni
FullRepo-ya yazır.

## Anlayışlar

- **Automation** - ad, növ (`kind`), trigger, təlimat (`instructions`, Markdown) və filtrlər. Settings → Automations bölməsində
  repozitoriya admini yaradır və dəyişir. AI token automation yarada və ya dəyişə bilməz (403): AI özünü planlaşdıra bilməz.
- **Run** - automation-ın bir icrası. Server yaradır (cədvəl, hadisə və ya "Run now").
- **Növlər**: `repo_analysis`, `pr_review`, `weekly_report`, `docs_freshness`, `security_review`, `performance_review`, `custom`.
- **Trigger-lər**: `schedule` (5 sahəli cron + saat qurşağı, minimum interval 15 dəqiqə) və `event` (`pull.opened`,
  `pull.updated`, `push`; `branchFilter` və `pathFilter` ilə).
- Eyni automation-ın əvvəlki run-ı hələ `pending`/`running` olarsa yeni run yaradılmır, "skipped" sayğacı artır.
  Server dayanıbsa, geriyə doğru yığılma (backlog) olmur.

## Run həyat dövrü

```
pending → running → completed | failed | cancelled
```

- `pending`: növbədədir, agent gözləyir (UI-da "Waiting for an agent").
- `running`: agent götürüb (`claim`). Kirayə (lease) default 30 dəqiqədir; `heartbeat` onu uzadır.
- Lease bitərsə run `pending`-ə qayıdır (`attempts+1`); 3 cəhddən sonra `failed`, `error: "timeout"`.
- Agent `failed` ilə bitirərsə eyni qayda ilə təkrar cəhd olunur (`"retry": false` göndərilməyibsə).
- 24 saat `pending` qalan run `failed` olur, `error: "no_agent"` (heç bir agent bağlanmayıb).
- Admin `pending`/`running` run-ı ləğv edə bilər (`cancelled`); ləğv olunmuş run-ı agent sonra bitirməyə çalışsa 409 alır.
- Run-lar silinmir, tarixçə qalır (repozitoriya səhifəsində Automations tabı).

## Tövsiyə olunan token

Agent üçün **ayrıca AI token** yaradın (`kind=ai`, aydın `agent` adı), yalnız lazım olan icazələrlə: oxuma (run-ları götürmək
üçün) və növlərin tələb etdiyi yazma icazələri (`report_finding`, `write_doc`, `write_report` və s.). Admin token verməyin.
Token yaratmaq üçün [MCP.md](MCP.md) sənədinə baxın. Run-ın `claimedActor` sahəsi (kim götürüb) serverdə qeyd olunur.

## Pull modeli (MCP)

Dövri işləyən istənilən agent (cədvəllə işləyən agent rutini, cron + CLI agent, CI schedule) növbəni özü yoxlayır:

1. `list_automation_runs` - `status=pending` (default); `repo` verməsəniz, bütün əlçatan repozitoriyaların növbəsi.
2. `claim_automation_run {repo, runId}` - run-ı götürür. Cavabda `instructions`, `context`, `leaseExpiresAt`.
   Başqa agent artıq götürübsə 409 `run_not_pending`: növbəti run-a keçin.
3. İşi görün: `instructions`-ı `context` ilə icra edin, nəticəni adi alətlərlə yazın (`report_finding`, `write_doc`,
   `mark_doc_outdated`, `write_report`).
4. `complete_automation_run {repo, runId, status, summary, outputs?, error?}`. `outputs` yalnız **eyni token**-in run
   götürüldükdən sonra yaratdığı/yenilədiyi id-ləri ehtiva edə bilər (`findings`, `docs`, `reports`); başqa id-lər 400 ilə
   rədd olunur. Heç nə tapılmayıbsa `outputs` boş qala bilər.

Context növə görə: bütün run-larda `repository`, `defaultBranch`, `head`, `since` (əvvəlki uğurlu run-ın head-i);
`pr_review` üçün `pull`; `weekly_report` üçün `period`; `docs_freshness` üçün `docs`; təhlil/təhlükəsizlik/performans üçün
`changedPaths` və `changedPathCount`.

### Nümunə agent promptu

```text
Sən FullRepo avtomatlaşdırma agentisən. Aşağıdakıları ardıcıl et:
1. list_automation_runs çağır (status=pending). Run yoxdursa, "növbə boşdur" yaz və dayan.
2. Hər run üçün claim_automation_run çağır. 409 run_not_pending alsan, növbəti run-a keç.
3. Cavabdakı instructions-ı context-ə uyğun icra et. Yalnız FullRepo alətlərindən oxuduğun faktlara əsaslan;
   rəqəm və fakt uydurma. Heç vaxt PR-ı təsdiqləmə və merge etmə.
4. Yaratdığın finding/sənəd/hesabat id-lərini topla.
5. complete_automation_run çağır: status=completed, qısa Markdown summary, outputs={findings,docs,reports}.
   İş alınmasa status=failed və error yaz.
```

## Push modeli (webhook)

Settings → Webhooks bölməsində webhook-u `automation.run.pending` hadisəsinə abunə edin (isteğe bağlı `automation.run.finished`).
Yeni run növbəyə düşəndə server sizin URL-ə POST göndərir: run id, automation id, ad, növ, repozitoriya açarı, trigger,
`context` və `instructions` (ilk 2000 simvol + `truncated` bayrağı). Qəbuledici agent başladır və ona run id-ni verir; agent
yenə də `claim_automation_run` ilə götürməlidir.

İmzanın yoxlanması (`X-FullRepo-Signature`, HMAC-SHA256), təkrar çatdırma və `deliveryId` üzrə dublikatların aradan
qaldırılması [AI-HUB-INTEGRATION.md](AI-HUB-INTEGRATION.md) sənədinin "Push webhooks" bölməsində təsvir olunub. Hadisə
təkrar gələ bilər: claim atomikdir, ikinci cəhd 409 alır.

## Nümunələr

Bunlar ümumi nümunələrdir, hazır məhsul inteqrasiyası deyil; öz agentinizə uyğunlaşdırın.

**1. Cədvəllə işləyən agent rutini.** Agentinizi (məsələn, Claude Code və ya başqa MCP klienti) FullRepo MCP serverinə dedicated
AI token ilə qoşun ([MCP.md](MCP.md)), hər 15-30 dəqiqədən bir yuxarıdakı promptla işə salın. Növbə boşdursa agent dərhal bitir.

**2. CI cron.** CI sistemində schedule job: agent CLI-ni qeyri-interaktiv rejimdə, token-i gizli dəyişən kimi verərək işə salır.

```yaml
# ümumi nümunə
schedule: "*/20 * * * *"
steps:
  - run: my-agent --mcp https://fullrepo.example/mcp --token "$FULLREPO_AI_TOKEN" --prompt-file automation-prompt.txt
```

**3. Webhook qəbuledicisi.**

```ts
// ümumi nümunə: imzanı yoxla, sonra agent-i run id ilə başlat
app.post('/hooks/fullrepo', rawBody, (req, res) => {
  if (!verify(req.body, req.header('X-FullRepo-Signature'), SECRET)) return res.sendStatus(401)
  const event = JSON.parse(req.body.toString())
  if (event.event === 'automation.run.pending') startAgent({ repo: event.repository.key, runId: event.run.id })
  res.sendStatus(202)
})
```

(`verify` funksiyası AI-HUB-INTEGRATION.md-dədir. Faktiki payload sahələrini server sənədləşdirməsi ilə yoxlayın.)

## Xətalar

| Kod | Mənası |
|---|---|
| 403 | AI token automation dəyişə bilməz; run-ı götürən token-dən başqası `complete` edə bilməz. |
| 409 `run_not_pending` | Run artıq götürülüb, bitib və ya ləğv olunub. |
| 400 | Yanlış output id-ləri (siyahı cavabdadır) və ya yanlış cron/saat qurşağı (`field` ilə). |
