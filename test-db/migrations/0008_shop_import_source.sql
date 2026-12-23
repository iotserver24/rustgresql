ALTER TABLE "shop_items" ADD COLUMN IF NOT EXISTS "import_source" text;

CREATE UNIQUE INDEX IF NOT EXISTS "shop_items_import_source_unique_idx"
  ON "shop_items" ("import_source")
  WHERE "import_source" IS NOT NULL;
