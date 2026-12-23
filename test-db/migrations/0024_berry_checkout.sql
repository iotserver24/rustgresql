CREATE TABLE IF NOT EXISTS "berry_checkout_sessions" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"user_id" uuid NOT NULL,
	"external_user_id" text NOT NULL,
	"pack_id" text NOT NULL,
	"status" text DEFAULT 'pending' NOT NULL,
	"expires_at" timestamp with time zone NOT NULL,
	"used_at" timestamp with time zone,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
CREATE TABLE IF NOT EXISTS "berry_packs" (
	"id" text PRIMARY KEY NOT NULL,
	"label" text NOT NULL,
	"coins" integer NOT NULL,
	"price_inr" integer NOT NULL,
	"active" boolean DEFAULT true NOT NULL,
	"sort_order" integer DEFAULT 0 NOT NULL,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL,
	"updated_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
CREATE TABLE IF NOT EXISTS "berry_payments" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"user_id" uuid NOT NULL,
	"checkout_session_id" uuid,
	"pack_id" text NOT NULL,
	"coins" integer NOT NULL,
	"amount" integer NOT NULL,
	"currency" text NOT NULL,
	"payment_id" text NOT NULL,
	"order_id" text,
	"status" text DEFAULT 'captured' NOT NULL,
	"raw" jsonb DEFAULT '{}'::jsonb NOT NULL,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL,
	CONSTRAINT "berry_payments_payment_id_idx" UNIQUE("payment_id")
);
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "berry_checkout_sessions_user_created_idx" ON "berry_checkout_sessions" USING btree ("user_id","created_at" DESC);
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "berry_checkout_sessions_status_expires_idx" ON "berry_checkout_sessions" USING btree ("status","expires_at");
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "berry_packs_active_sort_idx" ON "berry_packs" USING btree ("active","sort_order");
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "berry_payments_user_created_idx" ON "berry_payments" USING btree ("user_id","created_at" DESC);
--> statement-breakpoint
INSERT INTO "berry_packs" ("id", "label", "coins", "price_inr", "active", "sort_order")
VALUES
	('berries_100', 'Pocket Pack', 100, 49, true, 10),
	('berries_250', 'Snack Pack', 250, 119, true, 20),
	('berries_600', 'Sticker Stash', 600, 249, true, 30),
	('berries_1500', 'Collector Pack', 1500, 599, true, 40)
ON CONFLICT ("id") DO NOTHING;
--> statement-breakpoint
DO $$ BEGIN
 ALTER TABLE "berry_checkout_sessions" ADD CONSTRAINT "berry_checkout_sessions_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "public"."users"("id") ON DELETE cascade ON UPDATE no action;
EXCEPTION
 WHEN duplicate_object THEN null;
END $$;
--> statement-breakpoint
DO $$ BEGIN
 ALTER TABLE "berry_payments" ADD CONSTRAINT "berry_payments_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "public"."users"("id") ON DELETE cascade ON UPDATE no action;
EXCEPTION
 WHEN duplicate_object THEN null;
END $$;
--> statement-breakpoint
DO $$ BEGIN
 ALTER TABLE "berry_payments" ADD CONSTRAINT "berry_payments_checkout_session_id_berry_checkout_sessions_id_fk" FOREIGN KEY ("checkout_session_id") REFERENCES "public"."berry_checkout_sessions"("id") ON DELETE set null ON UPDATE no action;
EXCEPTION
 WHEN duplicate_object THEN null;
END $$;
