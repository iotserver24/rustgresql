ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "coins" integer DEFAULT 15 NOT NULL;
--> statement-breakpoint
CREATE TABLE IF NOT EXISTS "shop_items" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"slug" text NOT NULL,
	"name" text NOT NULL,
	"description" text DEFAULT '' NOT NULL,
	"price_coins" integer NOT NULL,
	"asset_url" text NOT NULL,
	"preview_video_url" text,
	"active" boolean DEFAULT true NOT NULL,
	"sort_order" integer DEFAULT 0 NOT NULL,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL,
	"updated_at" timestamp with time zone DEFAULT now() NOT NULL,
	CONSTRAINT "shop_items_slug_unique" UNIQUE("slug")
);
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "shop_items_active_sort_idx" ON "shop_items" USING btree ("active","sort_order");
--> statement-breakpoint
CREATE TABLE IF NOT EXISTS "user_shop_ownership" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"user_id" uuid NOT NULL,
	"item_id" uuid NOT NULL,
	"purchased_at" timestamp with time zone DEFAULT now() NOT NULL,
	CONSTRAINT "user_shop_ownership_user_item_idx" UNIQUE("user_id","item_id")
);
--> statement-breakpoint
DO $$ BEGIN
 ALTER TABLE "user_shop_ownership" ADD CONSTRAINT "user_shop_ownership_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "public"."users"("id") ON DELETE cascade ON UPDATE no action;
EXCEPTION
 WHEN duplicate_object THEN null;
END $$;
--> statement-breakpoint
DO $$ BEGIN
 ALTER TABLE "user_shop_ownership" ADD CONSTRAINT "user_shop_ownership_item_id_shop_items_id_fk" FOREIGN KEY ("item_id") REFERENCES "public"."shop_items"("id") ON DELETE cascade ON UPDATE no action;
EXCEPTION
 WHEN duplicate_object THEN null;
END $$;
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "user_shop_ownership_user_idx" ON "user_shop_ownership" USING btree ("user_id");
