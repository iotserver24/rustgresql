-- Raise catalog prices for stingy earn economy (existing rows only).
UPDATE "shop_items"
SET
	"price_coins" = CASE
		WHEN "price_coins" <= 15 THEN 250
		WHEN "price_coins" <= 50 THEN 350
		WHEN "price_coins" <= 120 THEN 500
		WHEN "price_coins" <= 300 THEN 800
		ELSE LEAST(GREATEST("price_coins" * 3, 1200), 2500)
	END,
	"updated_at" = now()
WHERE "active" = true;
