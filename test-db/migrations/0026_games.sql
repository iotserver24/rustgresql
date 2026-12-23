CREATE TABLE IF NOT EXISTS "user_game_state" (
  "user_id" uuid PRIMARY KEY NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
  "last_free_wheel_day" text,
  "total_earned" integer DEFAULT 0 NOT NULL,
  "total_lost" integer DEFAULT 0 NOT NULL,
  "wheel_spins" integer DEFAULT 0 NOT NULL,
  "coin_flips" integer DEFAULT 0 NOT NULL,
  "best_streak" integer DEFAULT 0 NOT NULL,
  "updated_at" timestamp with time zone DEFAULT now() NOT NULL
);
