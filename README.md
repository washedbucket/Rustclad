# Rustclad

[English](#rustclad) · [Türkçe](#türkçe) · [Español](#español) · [Русский](#русский) · [中文](#中文) · [日本語](#日本語)

An advanced SQL database aiming at PostgreSQL-class features, with several modes, written from scratch in Rust with no outside crates. Today it runs embedded in one file or as a server; more modes are planned.

- **Storage (SQLite-like):** B+trees in 4 KiB pages, one per table (keyed by rowid) and one per index; values over
  960 bytes go to overflow pages. A rollback journal makes commits atomic, and a crash leaves either the old or the
  new database. The file is locked to one process.
- **SQL (SQLite + MariaDB + PostgreSQL):** `"x"`, `` `x` `` and `[x]` identifiers; `?`, `?N`, `$N` and `:name`
  parameters; `::` and `CAST`; `INTEGER PRIMARY KEY`, `SERIAL`, `AUTO_INCREMENT` and `GENERATED AS IDENTITY`;
  upserts as `ON CONFLICT DO UPDATE/NOTHING`, `ON DUPLICATE KEY UPDATE`, `INSERT OR IGNORE/REPLACE`, `INSERT
  IGNORE` and `REPLACE INTO`; `RETURNING`; `LIMIT n OFFSET m`, `LIMIT m, n` and `FETCH FIRST`; inner, left and
  cross joins with `ON` or `USING`; `GROUP BY`/`HAVING` with aggregates; `UNION [ALL]`, `INTERSECT`, `EXCEPT`;
  scalar, `IN` and `EXISTS` subqueries (correlated too); `NOT NULL`, `UNIQUE`, `CHECK` and foreign keys with
  `ON DELETE CASCADE / SET NULL / RESTRICT`; `BEGIN`/`COMMIT`/`ROLLBACK`, where a failing statement inside a
  transaction is undone alone.
- **SQLite files:** `Database::import_sqlite(path)` reads a real SQLite 3 file (tables and their rows, indexes by
  rebuilding them, views and triggers kept as text) and `export_sqlite(path)` writes one back with freshly built
  b-trees. Not read: WITHOUT ROWID and virtual tables, partial and expression indexes. Not written: collation order
  in indexes, the freelist, `user_version`. Rowids of tables without an integer primary key are renumbered.
- **Server:** `rustclad FILE --serve [ADDR]` speaks the PostgreSQL wire protocol (simple and extended queries). `--mysql [ADDR]` adds the MySQL and MariaDB protocol (text queries; no prepared statements or passwords yet), so `mysql -h 127.0.0.1 -P 3306` and the MySQL drivers' plain queries work.

```sh
echo "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t (v) VALUES ('a'); SELECT * FROM t;" | rustclad data.rcl
rustclad data.rcl --serve 127.0.0.1:5432   # then: psql -h 127.0.0.1 -p 5432
```

Not yet: `WITH` queries, window functions, views, triggers, `RIGHT`/`FULL` joins, `VACUUM`, MariaDB prepared statements, and server authentication (so the server listens on loopback only). Deletes do not merge pages; space
returns when a table is dropped.

## Programs and downloads

- `rustclad`: the database.
- `rustclad-cli`, `rustclad-desktop`: the Rustclad console.

Built for Windows, macOS, Linux, FreeBSD, NetBSD and OpenBSD. Releases: <https://github.com/washedbucket/Rustclad/releases>. Website: <https://cascade-rs.com>.

License: BSD 3-Clause, see [LICENSE.md](LICENSE.md).

## Rustclad console

A backend console for Rustclad databases, in black and white. One database file, a table editor, a SQL editor, an automatic REST API and an MCP server. It runs as a desktop app, as WebAssembly in a browser, and as the `rustclad-cli` command. Self-hosting (Docker, GitHub connector, browser) lives in the Deployment repository under `rustclad/`.

```
rustclad-cli new shop            # creates shop.rcl and registers the project
rustclad-cli query shop "create table t (id integer primary key, v text); insert into t (v) values ('a'); select * from t"
rustclad-cli serve shop          # http://127.0.0.1:3000/rest/v1/t
rustclad-cli mcp shop            # for an agent
cargo run -p rustclad-ui --bin rustclad-desktop
```

License: BSD 3-Clause, see [LICENSE.md](LICENSE.md). See docs/ for every file.

---

## Türkçe

### Rustclad

PostgreSQL sınıfı özelliklerini hedefleyen, birkaç kipli, gelişmiş bir SQL veritabanı; Rust ile sıfırdan yazılmış ve dış crate kullanmaz. Bugün tek bir dosyada gömülü olarak veya sunucu olarak çalışır; diğer kipler planlanmaktadır.

- **Depolama (SQLite benzeri):** 4 KiB sayfalarda B+ ağaçları, her tablo için bir tane (rowid ile anahtarlı) ve her indeks için bir tane; 960 bayttan büyük değerler taşma sayfalarına gider. Bir geri alma günlüğü commit'leri atomik yapar; bir çökme ya eski ya da yeni veritabanını bırakır. Dosya tek bir sürece kilitlenir.
- **SQL (SQLite + MariaDB + PostgreSQL):** `"x"`, `` `x` `` ve `[x]` tanımlayıcıları; `?`, `?N`, `$N` ve `:name` parametreleri; `::` ve `CAST`; `INTEGER PRIMARY KEY`, `SERIAL`, `AUTO_INCREMENT` ve `GENERATED AS IDENTITY`; upsert'ler olarak `ON CONFLICT DO UPDATE/NOTHING`, `ON DUPLICATE KEY UPDATE`, `INSERT OR IGNORE/REPLACE`, `INSERT IGNORE` ve `REPLACE INTO`; `RETURNING`; `LIMIT n OFFSET m`, `LIMIT m, n` ve `FETCH FIRST`; `ON` veya `USING` ile iç, sol ve çapraz birleştirmeler; toplamalarla `GROUP BY`/`HAVING`; `UNION [ALL]`, `INTERSECT`, `EXCEPT`; skaler, `IN` ve `EXISTS` alt sorguları (ilişkili olanlar dahil); `NOT NULL`, `UNIQUE`, `CHECK` ve `ON DELETE CASCADE / SET NULL / RESTRICT` ile yabancı anahtarlar; `BEGIN`/`COMMIT`/`ROLLBACK`; işlemin içinde başarısız olan bir deyim yalnızca kendisi geri alınır.
- **SQLite dosyaları:** `Database::import_sqlite(path)` gerçek bir SQLite 3 dosyasını okur (tablolar ve satırları, indeksleri yeniden oluşturarak, görünümler ve tetikleyiciler metin olarak korunur); `export_sqlite(path)` ise yeni oluşturulmuş b-ağaçlarıyla bir dosya yazar. Okunmayanlar: WITHOUT ROWID ve sanal tablolar, kısmi ve ifade indeksleri. Yazılmayanlar: indekslerdeki sıralama düzeni, serbest liste, `user_version`. Tamsayı birincil anahtarı olmayan tabloların rowid'leri yeniden numaralandırılır.
- **Sunucu:** `rustclad FILE --serve [ADDR]` PostgreSQL ağ protokolünü konuşur (basit ve genişletilmiş sorgular). `--mysql [ADDR]` MySQL ve MariaDB protokolünü ekler (metin sorguları; henüz hazırlanmış deyimler ve parolalar yok); böylece `mysql -h 127.0.0.1 -P 3306` ve MySQL sürücülerinin düz sorguları çalışır.

```sh
echo "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t (v) VALUES ('a'); SELECT * FROM t;" | rustclad data.rcl
rustclad data.rcl --serve 127.0.0.1:5432   # then: psql -h 127.0.0.1 -p 5432
```

Henüz yok: `WITH` sorguları, pencere fonksiyonları, görünümler, tetikleyiciler, `RIGHT`/`FULL` birleştirmeleri, `VACUUM`, MariaDB hazırlanmış deyimleri ve sunucu kimlik doğrulaması (bu yüzden sunucu yalnızca loopback'te dinler). Silmeler sayfaları birleştirmez; alan, bir tablo bırakıldığında geri kazanılır.

### Programlar ve indirmeler

- `rustclad`: veritabanı.
- `rustclad-cli`, `rustclad-desktop`: Rustclad konsolu.

Windows, macOS, Linux, FreeBSD, NetBSD ve OpenBSD için derlenir. Sürümler: <https://github.com/washedbucket/Rustclad/releases>. Web sitesi: <https://cascade-rs.com>.

Lisans: BSD 3-Clause, bkz. [LICENSE.md](LICENSE.md).

### Rustclad console

Siyah beyaz renkte, Rustclad veritabanları için bir backend konsolu. Tek bir veritabanı dosyası, bir tablo düzenleyici, bir SQL düzenleyici, otomatik bir REST API ve bir MCP sunucusu. Masaüstü uygulaması olarak, tarayıcıda WebAssembly olarak ve `rustclad-cli` komutu olarak çalışır. Kendi sunucunuzda barındırma (Docker, GitHub bağlayıcısı, tarayıcı) Deployment deposunun `rustclad/` klasöründedir.

```
rustclad-cli new shop            # creates shop.rcl and registers the project
rustclad-cli query shop "create table t (id integer primary key, v text); insert into t (v) values ('a'); select * from t"
rustclad-cli serve shop          # http://127.0.0.1:3000/rest/v1/t
rustclad-cli mcp shop            # for an agent
cargo run -p rustclad-ui --bin rustclad-desktop
```

Lisans: BSD 3-Clause, bkz. [LICENSE.md](LICENSE.md). Her dosya için docs/ klasörüne bakın.

---

## Español

### Rustclad

Una base de datos SQL avanzada que apunta a funciones de clase PostgreSQL, con varios modos, escrita desde cero en Rust sin crates externos. Hoy se ejecuta integrada en un solo archivo o como servidor; se planean más modos.

- **Almacenamiento (tipo SQLite):** árboles B+ en páginas de 4 KiB, uno por tabla (indexado por rowid) y uno por índice; los valores de más de 960 bytes van a páginas de desbordamiento. Un diario de reversión hace atómicos los commits, y si hay un fallo queda la base de datos antigua o la nueva. El archivo queda bloqueado para un solo proceso.
- **SQL (SQLite + MariaDB + PostgreSQL):** identificadores `"x"`, `` `x` `` y `[x]`; parámetros `?`, `?N`, `$N` y `:name`; `::` y `CAST`; `INTEGER PRIMARY KEY`, `SERIAL`, `AUTO_INCREMENT` y `GENERATED AS IDENTITY`; upserts como `ON CONFLICT DO UPDATE/NOTHING`, `ON DUPLICATE KEY UPDATE`, `INSERT OR IGNORE/REPLACE`, `INSERT IGNORE` y `REPLACE INTO`; `RETURNING`; `LIMIT n OFFSET m`, `LIMIT m, n` y `FETCH FIRST`; combinaciones internas, izquierdas y cruzadas con `ON` o `USING`; `GROUP BY`/`HAVING` con agregados; `UNION [ALL]`, `INTERSECT`, `EXCEPT`; subconsultas escalares, `IN` y `EXISTS` (también correlacionadas); `NOT NULL`, `UNIQUE`, `CHECK` y claves foráneas con `ON DELETE CASCADE / SET NULL / RESTRICT`; `BEGIN`/`COMMIT`/`ROLLBACK`, donde una sentencia fallida dentro de una transacción se deshace por sí sola.
- **Archivos SQLite:** `Database::import_sqlite(path)` lee un archivo real de SQLite 3 (tablas y sus filas, índices reconstruyéndolos, vistas y disparadores conservados como texto) y `export_sqlite(path)` escribe uno con árboles b recién construidos. No se leen: tablas WITHOUT ROWID y tablas virtuales, índices parciales y de expresión. No se escriben: el orden de collation en los índices, la lista libre, `user_version`. Los rowid de las tablas sin clave primaria entera se renumeran.
- **Servidor:** `rustclad FILE --serve [ADDR]` habla el protocolo de red de PostgreSQL (consultas simples y extendidas). `--mysql [ADDR]` añade el protocolo de MySQL y MariaDB (consultas de texto; todavía sin sentencias preparadas ni contraseñas), de modo que `mysql -h 127.0.0.1 -P 3306` y las consultas simples de los drivers de MySQL funcionan.

```sh
echo "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t (v) VALUES ('a'); SELECT * FROM t;" | rustclad data.rcl
rustclad data.rcl --serve 127.0.0.1:5432   # then: psql -h 127.0.0.1 -p 5432
```

Aún no: consultas `WITH`, funciones de ventana, vistas, disparadores, combinaciones `RIGHT`/`FULL`, `VACUUM`, sentencias preparadas de MariaDB y autenticación del servidor (por eso el servidor escucha solo en loopback). Los borrados no fusionan páginas; el espacio se recupera cuando se elimina una tabla.

### Programas y descargas

- `rustclad`: la base de datos.
- `rustclad-cli`, `rustclad-desktop`: la consola de Rustclad.

Compilado para Windows, macOS, Linux, FreeBSD, NetBSD y OpenBSD. Versiones: <https://github.com/washedbucket/Rustclad/releases>. Sitio web: <https://cascade-rs.com>.

Licencia: BSD 3-Clause, véase [LICENSE.md](LICENSE.md).

### Rustclad console

Una consola de backend para bases de datos Rustclad, en blanco y negro. Un archivo de base de datos, un editor de tablas, un editor SQL, una API REST automática y un servidor MCP. Se ejecuta como aplicación de escritorio, como WebAssembly en un navegador y como comando `rustclad-cli`. El autoalojamiento (Docker, conector de GitHub, navegador) está en el repositorio Deployment, bajo `rustclad/`.

```
rustclad-cli new shop            # creates shop.rcl and registers the project
rustclad-cli query shop "create table t (id integer primary key, v text); insert into t (v) values ('a'); select * from t"
rustclad-cli serve shop          # http://127.0.0.1:3000/rest/v1/t
rustclad-cli mcp shop            # for an agent
cargo run -p rustclad-ui --bin rustclad-desktop
```

Licencia: BSD 3-Clause, véase [LICENSE.md](LICENSE.md). Consulta docs/ para cada archivo.

---

## Русский

### Rustclad

Продвинутая SQL-база данных, нацеленная на возможности уровня PostgreSQL, с несколькими режимами работы; написана с нуля на Rust без внешних крейтов. Сейчас работает встроенно в одном файле или как сервер; другие режимы запланированы.

- **Хранение (как в SQLite):** B+-деревья на страницах по 4 КиБ, по одному на таблицу (с ключом по rowid) и по одному на индекс; значения больше 960 байт уходят на страницы переполнения. Журнал отката делает коммиты атомарными: при сбое остаётся либо старая, либо новая база. Файл блокируется для одного процесса.
- **SQL (SQLite + MariaDB + PostgreSQL):** идентификаторы `"x"`, `` `x` `` и `[x]`; параметры `?`, `?N`, `$N` и `:name`; `::` и `CAST`; `INTEGER PRIMARY KEY`, `SERIAL`, `AUTO_INCREMENT` и `GENERATED AS IDENTITY`; upsert через `ON CONFLICT DO UPDATE/NOTHING`, `ON DUPLICATE KEY UPDATE`, `INSERT OR IGNORE/REPLACE`, `INSERT IGNORE` и `REPLACE INTO`; `RETURNING`; `LIMIT n OFFSET m`, `LIMIT m, n` и `FETCH FIRST`; внутренние, левые и перекрёстные соединения с `ON` или `USING`; `GROUP BY`/`HAVING` с агрегатами; `UNION [ALL]`, `INTERSECT`, `EXCEPT`; скалярные, `IN` и `EXISTS` подзапросы (в том числе коррелированные); `NOT NULL`, `UNIQUE`, `CHECK` и внешние ключи с `ON DELETE CASCADE / SET NULL / RESTRICT`; `BEGIN`/`COMMIT`/`ROLLBACK`, причём упавший оператор внутри транзакции откатывается сам по себе.
- **Файлы SQLite:** `Database::import_sqlite(path)` читает настоящий файл SQLite 3 (таблицы и их строки, индексы пересобираются, представления и триггеры сохраняются как текст), а `export_sqlite(path)` записывает обратно файл с заново построенными b-деревьями. Не читаются: WITHOUT ROWID и виртуальные таблицы, частичные и выражаемые индексы. Не записываются: порядок сортировки (collation) в индексах, список свободных страниц и `user_version`. Rowid таблиц без целочисленного первичного ключа перенумеровываются.
- **Сервер:** `rustclad FILE --serve [ADDR]` говорит по сетевому протоколу PostgreSQL (простые и расширенные запросы). `--mysql [ADDR]` добавляет протокол MySQL и MariaDB (текстовые запросы; подготовленных операторов и паролей пока нет), так что `mysql -h 127.0.0.1 -P 3306` и простые запросы драйверов MySQL работают.

```sh
echo "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t (v) VALUES ('a'); SELECT * FROM t;" | rustclad data.rcl
rustclad data.rcl --serve 127.0.0.1:5432   # then: psql -h 127.0.0.1 -p 5432
```

Пока не поддерживается: запросы `WITH`, оконные функции, представления, триггеры, соединения `RIGHT`/`FULL`, `VACUUM`, подготовленные операторы MariaDB и аутентификация на сервере (поэтому сервер слушает только loopback). Удаления не объединяют страницы; место возвращается, когда таблица удаляется.

### Программы и загрузки

- `rustclad`: база данных.
- `rustclad-cli`, `rustclad-desktop`: консоль Rustclad.

Собирается для Windows, macOS, Linux, FreeBSD, NetBSD и OpenBSD. Релизы: <https://github.com/washedbucket/Rustclad/releases>. Сайт: <https://cascade-rs.com>.

Лицензия: BSD 3-Clause, см. [LICENSE.md](LICENSE.md).

### Rustclad console

Консоль бэкенда для баз данных Rustclad, в чёрно-белом оформлении. Один файл базы данных, редактор таблиц, редактор SQL, автоматический REST API и сервер MCP. Работает как настольное приложение, как WebAssembly в браузере и как команда `rustclad-cli`. Самостоятельный хостинг (Docker, коннектор GitHub, браузер) находится в репозитории Deployment в папке `rustclad/`.

```
rustclad-cli new shop            # creates shop.rcl and registers the project
rustclad-cli query shop "create table t (id integer primary key, v text); insert into t (v) values ('a'); select * from t"
rustclad-cli serve shop          # http://127.0.0.1:3000/rest/v1/t
rustclad-cli mcp shop            # for an agent
cargo run -p rustclad-ui --bin rustclad-desktop
```

Лицензия: BSD 3-Clause, см. [LICENSE.md](LICENSE.md). Описание каждого файла — в docs/.

---

## 中文

### Rustclad

一个以 PostgreSQL 级功能为目标的高级 SQL 数据库，支持多种模式，使用 Rust 从零编写，不依赖外部 crate。目前可以嵌入到单个文件中运行，也可以作为服务器运行；更多模式仍在规划中。

- **存储（类似 SQLite）：** 使用 4 KiB 页面的 B+ 树，每个表一棵（以 rowid 为键），每个索引一棵；超过 960 字节的值存放在溢出页中。回滚日志保证提交的原子性，崩溃后要么保留旧数据库，要么保留新数据库。文件会被锁定给单个进程使用。
- **SQL（SQLite + MariaDB + PostgreSQL）：** 支持 `"x"`、`` `x` `` 和 `[x]` 形式的标识符；`?`、`?N`、`$N` 和 `:name` 参数；`::` 和 `CAST`；`INTEGER PRIMARY KEY`、`SERIAL`、`AUTO_INCREMENT` 和 `GENERATED AS IDENTITY`；upsert 语法包括 `ON CONFLICT DO UPDATE/NOTHING`、`ON DUPLICATE KEY UPDATE`、`INSERT OR IGNORE/REPLACE`、`INSERT IGNORE` 和 `REPLACE INTO`；`RETURNING`；`LIMIT n OFFSET m`、`LIMIT m, n` 和 `FETCH FIRST`；使用 `ON` 或 `USING` 的内连接、左连接和交叉连接；带聚合的 `GROUP BY`/`HAVING`；`UNION [ALL]`、`INTERSECT`、`EXCEPT`；标量子查询、`IN` 和 `EXISTS` 子查询（包括相关子查询）；`NOT NULL`、`UNIQUE`、`CHECK` 以及带 `ON DELETE CASCADE / SET NULL / RESTRICT` 的外键；`BEGIN`/`COMMIT`/`ROLLBACK`，事务中失败的语句会单独回滚。
- **SQLite 文件：** `Database::import_sqlite(path)` 可读取真正的 SQLite 3 文件（表及其行，通过重建来处理索引，视图和触发器以文本形式保留）；`export_sqlite(path)` 则会使用新构建的 b 树写回文件。不支持读取：WITHOUT ROWID 表和虚拟表、部分索引和表达式索引。不支持写入：索引中的排序规则、空闲列表、`user_version`。没有整数主键的表，其 rowid 会被重新编号。
- **服务器：** `rustclad FILE --serve [ADDR]` 使用 PostgreSQL 线路协议（支持简单查询和扩展查询）。`--mysql [ADDR]` 增加 MySQL 和 MariaDB 协议（支持文本查询；暂不支持预处理语句和密码），因此 `mysql -h 127.0.0.1 -P 3306` 以及 MySQL 驱动程序的普通查询均可使用。

```sh
echo "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t (v) VALUES ('a'); SELECT * FROM t;" | rustclad data.rcl
rustclad data.rcl --serve 127.0.0.1:5432   # then: psql -h 127.0.0.1 -p 5432
```

尚未支持：`WITH` 查询、窗口函数、视图、触发器、`RIGHT`/`FULL` 连接、`VACUUM`、MariaDB 预处理语句，以及服务器身份验证（因此服务器仅监听回环地址）。删除操作不会合并页面；表被删除时才会回收空间。

### 程序与下载

- `rustclad`：数据库。
- `rustclad`、`rustclad-desktop`：Rustclad 控制台。

支持 Windows、macOS、Linux、FreeBSD、NetBSD 和 OpenBSD。发布版本：<https://github.com/washedbucket/Rustclad/releases>。网站：<https://cascade-rs.com>。

许可证：BSD 3-Clause，见 [LICENSE.md](LICENSE.md)。

### Rustclad console

一个面向 Rustclad 数据库的、后端控制台，采用黑白配色。包含一个数据库文件、表编辑器、SQL 编辑器、自动生成的 REST API 以及一个 MCP 服务器。它可以作为桌面应用运行，也可以作为浏览器中的 WebAssembly 运行，还可以作为 `rustclad-cli` 命令运行。自托管（Docker、GitHub 连接器、浏览器）位于 Deployment 仓库的 `rustclad/` 下。

```
rustclad-cli new shop            # creates shop.rcl and registers the project
rustclad-cli query shop "create table t (id integer primary key, v text); insert into t (v) values ('a'); select * from t"
rustclad-cli serve shop          # http://127.0.0.1:3000/rest/v1/t
rustclad-cli mcp shop            # for an agent
cargo run -p rustclad-ui --bin rustclad-desktop
```

许可证：BSD 3-Clause，见 [LICENSE.md](LICENSE.md)。每个文件的说明请参见 docs/。

---

## 日本語

### Rustclad

PostgreSQL 級の機能を目指す、複数のモードを備えた高度な SQL データベースです。外部クレートを使わず、Rust でゼロから書かれています。現在は 1 つのファイルに組み込まれた形式、またはサーバーとして動作します。他のモードも計画されています。

- **ストレージ（SQLite 風）：** 4 KiB のページ上の B+ ツリーで、テーブルごとに 1 つ（rowid をキーとする）、インデックスごとに 1 つ作られます。960 バイトを超える値はオーバーフローページに格納されます。ロールバックジャーナルによりコミットはアトミックに行われ、クラッシュしても古いデータベースか新しいデータベースのどちらかが残ります。ファイルは 1 つのプロセスにロックされます。
- **SQL（SQLite + MariaDB + PostgreSQL）：** `"x"`、`` `x` ``、`[x]` の識別子。`?`、`?N`、`$N`、`:name` のパラメーター。`::` と `CAST`。`INTEGER PRIMARY KEY`、`SERIAL`、`AUTO_INCREMENT`、`GENERATED AS IDENTITY`。アップサートとして `ON CONFLICT DO UPDATE/NOTHING`、`ON DUPLICATE KEY UPDATE`、`INSERT OR IGNORE/REPLACE`、`INSERT IGNORE`、`REPLACE INTO`。`RETURNING`。`LIMIT n OFFSET m`、`LIMIT m, n`、`FETCH FIRST`。`ON` または `USING` を使う内部結合、左結合、交差結合。集約を伴う `GROUP BY`/`HAVING`。`UNION [ALL]`、`INTERSECT`、`EXCEPT`。スカラー、`IN`、`EXISTS` のサブクエリ（相関サブクエリを含む）。`NOT NULL`、`UNIQUE`、`CHECK`、および `ON DELETE CASCADE / SET NULL / RESTRICT` を持つ外部キー。`BEGIN`/`COMMIT`/`ROLLBACK`（トランザクション内で失敗した文は、その文だけが取り消されます）。
- **SQLite ファイル：** `Database::import_sqlite(path)` は実際の SQLite 3 ファイルを読み込みます（テーブルとその行、インデックスは再構築、ビューとトリガーはテキストとして保持）。`export_sqlite(path)` は、新しく構築した B ツリーでファイルを書き出します。読み込まれないもの：WITHOUT ROWID とバーチャルテーブル、部分インデックスと式インデックス。書き出されないもの：インデックスの照合順序、フリーリスト、`user_version`。整数の主キーを持たないテーブルの rowid は振り直されます。
- **サーバー：** `rustclad FILE --serve [ADDR]` は PostgreSQL のワイヤープロトコル（単純クエリと拡張クエリ）で通信します。`--mysql [ADDR]` は MySQL と MariaDB のプロトコルを追加します（テキストクエリのみ。プリペアドステートメントとパスワードはまだ未対応）。そのため `mysql -h 127.0.0.1 -P 3306` や、MySQL ドライバーの通常のクエリが使えます。

```sh
echo "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t (v) VALUES ('a'); SELECT * FROM t;" | rustclad data.rcl
rustclad data.rcl --serve 127.0.0.1:5432   # then: psql -h 127.0.0.1 -p 5432
```

未対応のもの：`WITH` クエリ、ウィンドウ関数、ビュー、トリガー、`RIGHT`/`FULL` 結合、`VACUUM`、MariaDB のプリペアドステートメント、サーバー認証（そのためサーバーはループバックでのみ待ち受けます）。削除時にページは統合されません。テーブルを削除したときに領域が戻ります。

### プログラムとダウンロード

- `rustclad`：データベース。
- `rustclad`、`rustclad-desktop`：Rustclad コンソール。

Windows、macOS、Linux、FreeBSD、NetBSD、OpenBSD 向けにビルドできます。リリース：<https://github.com/washedbucket/Rustclad/releases>。ウェブサイト：<https://cascade-rs.com>。

ライセンス：BSD 3-Clause。詳細は [LICENSE.md](LICENSE.md) を参照してください。

### Rustclad console

Rustclad データベース向けの、白黒の バックエンドコンソールです。1 つのデータベースファイル、テーブルエディター、SQL エディター、自動生成される REST API、MCP サーバーを備えています。デスクトップアプリとして、ブラウザー内の WebAssembly として、そして `rustclad-cli` コマンドとして動作します。セルフホスティング（Docker、GitHub コネクター、ブラウザー）は Deployment リポジトリの `rustclad/` にあります。

```
rustclad-cli new shop            # creates shop.rcl and registers the project
rustclad-cli query shop "create table t (id integer primary key, v text); insert into t (v) values ('a'); select * from t"
rustclad-cli serve shop          # http://127.0.0.1:3000/rest/v1/t
rustclad-cli mcp shop            # for an agent
cargo run -p rustclad-ui --bin rustclad-desktop
```

ライセンス：BSD 3-Clause。詳細は [LICENSE.md](LICENSE.md) を参照してください。各ファイルの説明は docs/ にあります。
