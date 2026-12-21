# Benchmarks

Compared with: SQLite (database engine).

Measured on Windows 11, 12 threads, 32 GB RAM, RTX 4050, with other programs running. Times in milliseconds, lower is better.

| case | Rustclad | SQLite |
|---|---|---|
| insert 100k rows in one transaction | 153.5 | 62.0 |
| create an index | 59.6 | 26.1 |
| 100k lookups by primary key | 488.7 | 4400.6 |
| 1000 lookups by index, 100 rows each | 133.8 | 284.6 |
| 20 aggregate scans | 228.4 | 396.7 |
| 10 joins of 100k rows | 652.6 | 46.2 |
| update 100k rows in one transaction | 391.8 | 103.7 |
| 200 single-row commits | 624.9 | 751.6 |
| delete half | 218.1 | 90.7 |
| file size MB | 7.0 | 4.8 |
| peak RAM MB | 27.8 | 9.8 |
