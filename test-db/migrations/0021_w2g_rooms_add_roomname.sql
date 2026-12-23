-- NOTE: 0020_w2g_rooms.sql already creates "room_name" in its CREATE TABLE, so a
-- bare ADD COLUMN here aborted the whole migration run on any fresh database with
-- `column "room_name" of relation "w2g_rooms" already exists`. Guarded so this is a
-- no-op on fresh installs while still patching databases created before 0020 gained
-- the column. ALTER ... DROP NOT NULL is already idempotent.
ALTER TABLE "w2g_rooms" ADD COLUMN IF NOT EXISTS "room_name" text NOT NULL DEFAULT '';
ALTER TABLE "w2g_rooms" ALTER COLUMN "anime_id" DROP NOT NULL;
ALTER TABLE "w2g_rooms" ALTER COLUMN "episode_number" DROP NOT NULL;
ALTER TABLE "w2g_rooms" ALTER COLUMN "anime_title" DROP NOT NULL;
ALTER TABLE "w2g_rooms" ALTER COLUMN "anime_poster" DROP NOT NULL;
