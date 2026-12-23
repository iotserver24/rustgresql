CREATE TABLE IF NOT EXISTS "streaming_server_daily" (
  "server_id" text NOT NULL,
  "day" text NOT NULL,
  "checks" integer DEFAULT 0 NOT NULL,
  "ok_checks" integer DEFAULT 0 NOT NULL,
  "avg_response_ms" integer,
  CONSTRAINT "streaming_server_daily_server_day_pk" PRIMARY KEY ("server_id","day")
);
