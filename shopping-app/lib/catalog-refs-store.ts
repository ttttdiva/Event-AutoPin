import { getDatabase } from "./database";
import { decodeCatalogSnapshot, parseCatalogSnapshot, type CatalogSnapshot } from "./catalog-refs";

/** Separate metadata table: never replaces circles, items, or event ZIP assets. */
async function catalogDb() {
  const db = await getDatabase();
  await db.execAsync("CREATE TABLE IF NOT EXISTS catalog_ref_snapshots (event_uid TEXT PRIMARY KEY, snapshot_json TEXT NOT NULL)");
  return db;
}
export async function readCatalogSnapshot(eventUid: string): Promise<CatalogSnapshot | null> {
  const db = await catalogDb();
  const row = await db.getFirstAsync<{snapshot_json: string}>(
    "SELECT snapshot_json FROM catalog_ref_snapshots WHERE event_uid = ?", eventUid);
  return row ? decodeCatalogSnapshot(row.snapshot_json, eventUid) : null;
}
export async function saveCatalogSnapshot(eventUid: string, snapshot: CatalogSnapshot): Promise<void> {
  // Re-project allowed metadata fields, ensuring that no session token or URL is persisted.
  const verified = parseCatalogSnapshot(snapshot, eventUid);
  const raw = JSON.stringify(verified);
  if (raw.length > 2_000_000) throw new Error("お品書き参照データが大きすぎます");
  const db = await catalogDb();
  await db.runAsync("INSERT INTO catalog_ref_snapshots(event_uid,snapshot_json) VALUES (?,?) ON CONFLICT(event_uid) DO UPDATE SET snapshot_json=excluded.snapshot_json", eventUid, raw);
}
