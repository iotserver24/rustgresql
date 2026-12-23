ALTER TABLE "shop_items"
  ADD COLUMN IF NOT EXISTS "kind" text DEFAULT 'avatar_frame' NOT NULL,
  ADD COLUMN IF NOT EXISTS "access_mode" text DEFAULT 'sell' NOT NULL,
  ADD COLUMN IF NOT EXISTS "media_type" text DEFAULT 'image' NOT NULL,
  ADD COLUMN IF NOT EXISTS "thumbnail_url" text;

UPDATE "shop_items"
SET
  "kind" = COALESCE(NULLIF("kind", ''), 'avatar_frame'),
  "access_mode" = COALESCE(NULLIF("access_mode", ''), 'sell'),
  "media_type" = COALESCE(NULLIF("media_type", ''), 'image')
WHERE "kind" IS NULL
  OR "kind" = ''
  OR "access_mode" IS NULL
  OR "access_mode" = ''
  OR "media_type" IS NULL
  OR "media_type" = '';

CREATE INDEX IF NOT EXISTS "shop_items_kind_access_idx"
  ON "shop_items" ("kind", "access_mode", "active", "sort_order");

ALTER TABLE "anime_comments"
  ADD COLUMN IF NOT EXISTS "metadata" jsonb DEFAULT '{}'::jsonb NOT NULL;
