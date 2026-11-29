"""Copy the scale-db synthetic rows into the extracted T3 schema fixtures."""
import sqlite3
from contextlib import closing
from pathlib import Path

fixtures = Path(__file__).resolve().parents[1] / "fixtures"


def columns(db, table):
    return {row[1] for row in db.execute(f"PRAGMA table_info({table})")}


with closing(sqlite3.connect("scale.sqlite")) as source:
    tables = source.execute(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'"
    ).fetchall()
    for schema in sorted(fixtures.glob("t3-schema-*.sql")):
        label = schema.stem.removeprefix("t3-schema-")
        with closing(sqlite3.connect(f"{label}.sqlite")) as target, target:
            target.executescript(schema.read_text())
            # Match schema-compat.py: leave each schema's own migration ledger intact.
            for (table,) in tables:
                if table == "effect_sql_migrations":
                    continue
                shared = sorted(columns(source, table) & columns(target, table))
                if shared:
                    names = ",".join(shared)
                    marks = ",".join("?" for _ in shared)
                    rows = source.execute(f"SELECT {names} FROM {table}")
                    target.executemany(f"INSERT INTO {table}({names}) VALUES ({marks})", rows)

    with closing(sqlite3.connect("empty.sqlite")) as target:
        target.executescript((fixtures / "t3-schema.sql").read_text())
    # Two ids with the same suffix exercise Trace's ambiguous-id diagnostic.
    with closing(sqlite3.connect("ambiguous.sqlite")) as target, target:
        source.backup(target)
        target.execute(
            "UPDATE orchestration_v2_projection_threads "
            "SET thread_id = thread_id || '-shared' WHERE thread_id IN ('t-00004', 't-00005')"
        )
