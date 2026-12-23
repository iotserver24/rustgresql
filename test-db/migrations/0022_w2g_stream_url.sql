ALTER TABLE "w2g_rooms" ADD COLUMN "stream_url" text;
ALTER TABLE "w2g_rooms" ADD COLUMN "stream_headers" jsonb DEFAULT 'null'::jsonb;
