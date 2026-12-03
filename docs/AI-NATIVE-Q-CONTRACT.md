# Q — Search & Graph Quality: müqavilə

Kod: `cli/crates/fullrepo-server/src/graph/lang.rs` (+ `lang/*.rs`), `src/graph/build.rs`, `src/generated.rs`,
`src/search.rs`. Analizator qaydalarının tam siyahısı: `docs/AI-NATIVE-M-CONTRACT.md` → A3 "Q additions".
Ölçmə: `benchmarks/graph/results/2026-12-04-q/summary.md`.

## Məqsəd və sərhəd
Recall-u precision-u pisləşdirmədən artırmaq, `candidate`/`ambiguous`/dinamik əlaqələrin keyfiyyətini yaxşılaşdırmaq,
incremental build-də lazımsız relink-i azaltmaq, generated fayllar üçün konfiqurasiya edilə bilən qayda. Bütün qaydalar
universaldır (dil qaydaları, layihəyə xüsusi kod yoxdur). Yeni REST endpoint, MCP alət, DB migrasiyası yoxdur; agent
yaddaşı/keşi yoxdur. `EXTRACTOR_VERSION` 1 → 2, `GRAPH_VERSION` 2 → 3: köhnə faktlar və qraflar avtomatik yenidən qurulur.

## Nə dəyişdi
- **Precision** (M5 judging-in səhv nümunələri): lokal adlar (parametrlər, generic və destructuring parametrlər,
  `let/const/var`, dövr, lambda/closure, Python təyinatları) istinad sayılmır; çağırış formalı deklarasiyalar
  (JS/C# `name(a) {`, Rust enum variantları və pattern-lər) istinad deyil; ad üzrə təxmin yalnız uyğun növə (receiver-siz
  çağırış → funksiya, tip mövqeyi → tip, receiver çağırışı → metod); faylın özündə elan olunan ad, dilin verdiyi ad
  (Rust prelude, Python builtins, JS qlobalları, C# sistem tipləri), layihədə olmayan başlanğıcla qualified yol və
  Rust-da istənilən qualified yol təxmin edilmir; importun hədəfində olmayan ad başqa yerdə axtarılmır; açıq import
  glob importdan üstündür; bir faylda bir neçə tərif (`#[cfg]` variantları) həmin fayla bağlanır.
- **Dinamik**: PHP-də closure saxlayan dəyişənin çağırışı dinamik deyil (callable parametr dinamik qalır); Python
  `getattr(x, "sabit")` dinamik deyil.
- **Recall**: re-export-lar (Python paket `__init__`, JS `export … from`, Rust `pub use`, re-export olunmuş və inline
  modullar) 3 addımadək izlənir; `self`/`this`/`Self` metodları base class/trait/interface və Rust-da eyni crate-in digər
  `impl` bloklarında axtarılır; C# receiver-siz çağırış öz class metodudur, C# üst namespace-ləri görür; Rust `mod x;
  use x::*` lokal modula bağlanır; yeni istinadlar: JSX (atributlu və self-closing), PHP/C# parametr və lokal tipləri,
  Rust `&`/`mut`/`dyn`/`impl` arxasındakı tiplər, `Type::item`/`Type.Member` qarşısındakı tip, Rust `Type::new`, PHP
  `use Trait;` (extends).
- **Incremental relink**: "namespace-li fayl dəyişdi → dilin bütün namespace-li faylları relink" qaydası çıxarıldı.
  Dəyişən adlar = tərifi (növ, export, container) həqiqətən dəyişən adlar; namespace dəyişəndə faylın bütün adları və
  `namespace <ns>` işarələri. Linker namespace axtarışında yalnız adı təyin edən faylları, təxmində isə hədəf faylı
  `deps_paths`-a yazır; C# `using`-in namespace mövcudluğu `namespace <ns>` adı ilə qeyd olunur.
- **Generated fayllar**: commit-in `.gitattributes` faylları (`linguist-generated`, `=true/false`, `-`, `!`; git
  qaydaları: son uyğun sətir, dərin qovluq üstündür, `/` ilə anchor, `*`/`?`/`**`). Belə fayllar qrafda analiz
  olunmur (`coverage.generated`, fayl `reason: "generated"`), code/symbol axtarışından çıxarılır
  (`index.skipped.generated`, `skippedPaths` reason `generated`); path axtarışı və oxuma dəyişmir. Qaydalar dəyişəndə
  qraf sıfırdan qurulur; hələ indekslənməmiş `.gitattributes` qrafı `partial` saxlayır. Default qayda yoxdur: atribut
  olmayan repoda davranış dəyişmir. `graph_dump` eyni qaydanı tətbiq edir.

- **Java** (yeni analizator, `lang/java.rs`, `Lang::Java`, `.java`): `package` faylın namespace-idir; `import a.b.C`,
  `import a.b.*`, `import static a.b.C.m` / `.*`, nested tip importu (`import a.Outer.Inner`); eyni paket, `java.lang`
  adları, receiver-siz və `super.` çağırışları (öz class → base class), `Type.method()`, `Type::method`, annotasiyalar
  (`@Inject`), `throws` tipləri, parametr və sahə tipləri, record, enum konstruktorları; `Class.forName`,
  `getMethod`/`getDeclaredMethod` dinamikdir. Java üçün ada görə təxmin yoxdur: etibarlı Java hər tipi import, paket,
  `java.lang` və ya tam adla yazır.
- **TS/JS**: `export default` simvolu qeyd olunur (`SymbolFact.default_export`), `import X from` və
  `export { default as X } from` ona bağlanır (Next.js komponentləri); constructor parametr property-lərinin tipləri
  (`constructor(private readonly s: UserService)`, Angular DI) istinaddır.
- **C#/Java nested tiplər** namespace üzvü sayılmır; `Outer.Inner` və nested import outer tipin içində axtarılır.
  Generic bound-lar (`<T extends A>`, `<? extends A>`) `extends` edge deyil, tip istinadıdır.
- **Config faylları**: linker-in config-dən oxuduğu hissə (`config_projection`: composer `autoload` PSR-4,
  `package.json` `name`/`source`/`module`/`main`, tsconfig `extends`/`baseUrl`/`paths`, Cargo paket adı və lib/bin yolları,
  `pyproject.toml` yalnız mövcudluq) dəyişməyibsə config edit-i (dependency versiya bump-ı) heç bir faylı relink etmir.

## Ölçmə (məqsədyönlü; tam benchmark bütün optimization mərhələlərindən sonra)
Ölçmə flask, ripgrep, FullRepo `cli` və FullRepo TS üzərində aparılıb. M5-də "wrong" sayılan judged sətirlərdən heç biri
qalmadı (flask 32, ripgrep 33, fullrepo-cli 20). "Correct" sətirlərdən 4-ü itdi: generic `S::Error::f` üzərində 3
ambiguous və 1 struct literal candidate. Bundan əlavə 30 candidate `resolved`-a keçdi.

`resolved` edge-lərin dəyişməsi:

| Layihə | Əvvəl | Sonra |
|---|---|---|
| flask | 195 | 550 |
| ripgrep | 608 | 1 854 |
| fullrepo-cli | 1 967 | 4 588 |
| TS | 452 | 709 |

`candidate` + `ambiguous` sayı fullrepo-cli-də 749-dan 10-a düşdü. Yeni `resolved` edge-lərdən 140 təsadüfi nümunə
yoxlandı, səhv tapılmadı.

## Testlər
Yeni unit testlər:
- `lang`: lokal adlar, PHP closure və `getattr`, deklarasiyalar, JSX, parametr tipləri və tip sahibləri, re-export-lar,
  növ/scope/dil qaydaları, base class və `impl` blokları, Rust lokal modul və glob kölgələnməsi.
- `build`: real analizatorla namespace, re-export, namespace-in yaranıb-yox olması addımlarında incremental build-in full
  build-ə bərabər olması və 10 aidiyyətsiz faylın relink olunmaması; generated qaydaları və pending `.gitattributes`.
- `generated`: git precedence qaydaları.

İnteqrasiya testi: `graph_map::generated_files_stay_out_of_the_graph_and_of_code_search`.

Java/Next.js/Angular və real commit relink ölçməsi: `summary.md`-nin sonu. gson importları 1 147/1 147, commerce
210/210, angular 282/282 oracle ilə üst-üstə düşür; Slim (PHP) 20 real commit: Q-dan əvvəl 2 000 fayl linklənirdi,
indi 66, hər addımda incremental = full. Əlavə testlər: Java golden fixture və `java` unit testi, default export,
`config_edits_outside_what_linkers_read_relink_nothing`, `replay_git_history` (ignored, `REPLAY_REPO`).
