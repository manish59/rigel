-- ShopKit databases, tables and seed data. Mounted into /docker-entrypoint-initdb.d.
-- Identity customers and OAuth clients are seeded by the identity service on startup.

CREATE DATABASE identity;
CREATE DATABASE catalog;
CREATE DATABASE orders;

\connect identity

CREATE TABLE IF NOT EXISTS users (
  id uuid PRIMARY KEY,
  email text UNIQUE NOT NULL,
  name text NOT NULL,
  password_hash text NOT NULL,
  verified boolean NOT NULL DEFAULT false,
  role text NOT NULL DEFAULT 'customer',
  created_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE IF NOT EXISTS oauth_clients (
  client_id text PRIMARY KEY,
  secret_hash text NOT NULL,
  scopes text NOT NULL
);

\connect catalog

CREATE TABLE IF NOT EXISTS categories (
  id serial PRIMARY KEY,
  slug text UNIQUE NOT NULL,
  name text NOT NULL
);
CREATE TABLE IF NOT EXISTS products (
  sku text PRIMARY KEY,
  name text NOT NULL,
  description text NOT NULL DEFAULT '',
  category_id int NOT NULL REFERENCES categories(id),
  price_cents int NOT NULL CHECK (price_cents > 0),
  stock int NOT NULL CHECK (stock >= 0),
  active boolean NOT NULL DEFAULT true,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS products_category_idx ON products (category_id);
CREATE TABLE IF NOT EXISTS reservations (
  order_id uuid NOT NULL,
  sku text NOT NULL,
  quantity int NOT NULL,
  status text NOT NULL DEFAULT 'RESERVED',
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (order_id, sku)
);
-- Not in the contract: keys of events already handled, so replays change nothing.
CREATE TABLE IF NOT EXISTS processed_events (
  key text PRIMARY KEY,
  at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO categories (slug, name) VALUES
  ('electronics', 'Electronics'),
  ('books', 'Books'),
  ('home', 'Home'),
  ('toys', 'Toys'),
  ('sports', 'Sports'),
  ('grocery', 'Grocery')
ON CONFLICT DO NOTHING;

INSERT INTO products (sku, name, description, category_id, price_cents, stock)
SELECT v.sku, v.name, v.description, c.id, v.price_cents, v.stock
FROM (VALUES
  ('ELEC-001', 'Wireless Earbuds', 'Bluetooth 5.3 earbuds with charging case and 24 hours of battery.', 'electronics', 4999, 100000),
  ('ELEC-002', 'USB-C Fast Charger 65W', 'Compact GaN charger for laptops, tablets and phones.', 'electronics', 3499, 100000),
  ('ELEC-003', 'Mechanical Keyboard', 'Hot-swappable mechanical keyboard with tactile switches.', 'electronics', 8999, 100000),
  ('ELEC-004', '27 inch 4K Monitor', 'IPS display with 99 percent sRGB and USB-C power delivery.', 'electronics', 32999, 100000),
  ('ELEC-005', 'Noise Cancelling Headphones', 'Over-ear headphones with adaptive noise cancelling.', 'electronics', 19999, 100000),
  ('ELEC-006', 'Portable Bluetooth Speaker', 'Waterproof speaker with 12 hours of playback.', 'electronics', 5999, 100000),
  ('ELEC-007', 'Smart Watch Series 5', 'Fitness tracking, GPS and a week of battery life.', 'electronics', 24999, 100000),
  ('ELEC-008', '65 inch OLED TV', '4K OLED television with HDR and a 120 Hz panel.', 'electronics', 149999, 100000),
  ('BOOK-001', 'The Pragmatic Tester', 'A practical guide to testing real systems end to end.', 'books', 2999, 100000),
  ('BOOK-002', 'Designing Data Pipelines', 'Patterns for reliable streaming and batch data systems.', 'books', 4599, 100000),
  ('BOOK-003', 'Learning Rust the Easy Way', 'A friendly introduction to ownership, traits and async.', 'books', 3999, 100000),
  ('BOOK-004', 'The Clean Architect', 'Boundaries, dependencies and keeping software soft.', 'books', 3499, 100000),
  ('BOOK-005', 'Cooking for Engineers', 'Repeatable recipes with measurements and timings.', 'books', 2599, 100000),
  ('BOOK-006', 'A Short History of the Internet', 'From ARPANET to the modern web in 300 pages.', 'books', 1999, 100000),
  ('BOOK-007', 'Mindful Mornings', 'A pocket journal for calmer, more focused days.', 'books', 1299, 100000),
  ('BOOK-008', 'The Night Library', 'A mystery novel set in a city that never closes its archives.', 'books', 1499, 100000),
  ('HOME-001', 'Ceramic Coffee Mug Set', 'Set of four 350 ml stoneware mugs.', 'home', 2499, 100000),
  ('HOME-002', 'Cast Iron Skillet 12 inch', 'Pre-seasoned skillet for stove, oven and campfire.', 'home', 3999, 100000),
  ('HOME-003', 'LED Desk Lamp', 'Dimmable desk lamp with wireless charging base.', 'home', 4499, 100000),
  ('HOME-004', 'Memory Foam Pillow', 'Contoured pillow with a cooling cover.', 'home', 3299, 100000),
  ('HOME-005', 'Cotton Bath Towels 4-Pack', 'Soft, quick-drying 600 gsm cotton towels.', 'home', 2999, 100000),
  ('HOME-006', 'Robot Vacuum Cleaner', 'Self-emptying robot vacuum with room mapping.', 'home', 29999, 100000),
  ('HOME-007', 'Stainless Steel Water Bottle', 'Insulated 750 ml bottle that keeps drinks cold for a day.', 'home', 1999, 100000),
  ('HOME-008', 'Scented Soy Candle', 'Hand-poured soy candle with cedar and amber notes.', 'home', 1499, 100000),
  ('TOYS-001', 'Wooden Building Blocks', '100-piece set of natural wood blocks.', 'toys', 2999, 100000),
  ('TOYS-002', 'Remote Control Car', 'Rechargeable 1:16 scale off-road car.', 'toys', 3999, 100000),
  ('TOYS-003', '1000 Piece Jigsaw Puzzle', 'Mountain landscape puzzle with a poster guide.', 'toys', 1699, 100000),
  ('TOYS-004', 'Plush Teddy Bear', 'Super soft 40 cm teddy bear.', 'toys', 1899, 100000),
  ('TOYS-005', 'Science Experiment Kit', 'Twenty safe experiments for curious kids aged 8 and up.', 'toys', 2799, 100000),
  ('TOYS-006', 'Strategy Board Game', 'Two to five players, ninety minutes of tense trading.', 'toys', 3499, 100000),
  ('TOYS-007', 'Toy Train Set', 'Battery train with 30 tracks and a station.', 'toys', 4999, 100000),
  ('TOYS-008', 'Sticker Activity Book', 'Over 500 reusable stickers and scenes.', 'toys', 499, 100000),
  ('SPRT-001', 'Yoga Mat 6mm', 'Non-slip mat with carrying strap.', 'sports', 2499, 100000),
  ('SPRT-002', 'Adjustable Dumbbell Pair', 'Pair of dumbbells adjustable from 2 to 24 kg.', 'sports', 19999, 100000),
  ('SPRT-003', 'Running Shoes', 'Lightweight trainers with responsive foam.', 'sports', 8999, 100000),
  ('SPRT-004', 'Resistance Band Set', 'Five bands with handles and a door anchor.', 'sports', 1999, 100000),
  ('SPRT-005', 'Insulated Cycling Jacket', 'Windproof jacket with reflective trim.', 'sports', 7999, 100000),
  ('SPRT-006', 'Trekking Poles Pair', 'Telescoping carbon poles with cork grips.', 'sports', 5999, 100000),
  ('SPRT-007', 'Football Size 5', 'Match quality, machine-stitched football.', 'sports', 2299, 100000),
  ('SPRT-008', 'Jump Rope Pro', 'Ball-bearing speed rope with foam handles.', 'sports', 1299, 100000),
  ('GROC-001', 'Organic Coffee Beans 1kg', 'Medium roast, single origin arabica beans.', 'grocery', 1899, 100000),
  ('GROC-002', 'Extra Virgin Olive Oil 1L', 'Cold-pressed olive oil from a family grove.', 'grocery', 1599, 100000),
  ('GROC-003', 'Dark Chocolate 85 percent', 'Pack of five 100 g bars.', 'grocery', 999, 100000),
  ('GROC-004', 'Rolled Oats 2kg', 'Whole grain oats for porridge and baking.', 'grocery', 599, 100000),
  ('GROC-005', 'Green Tea Sampler', 'Twenty pyramid bags in four varieties.', 'grocery', 799, 100000),
  ('GROC-006', 'Basmati Rice 5kg', 'Aged long-grain basmati rice.', 'grocery', 1399, 100000),
  ('GROC-007', 'Mixed Nuts 500g', 'Roasted almonds, cashews and walnuts.', 'grocery', 1199, 100000),
  ('GROC-008', 'Sparkling Water 24-Pack', 'Natural mineral water, 330 ml cans.', 'grocery', 199, 100000),
  ('TEST-LIMITED', 'Limited Edition Test Item', 'Only three in stock. Used by stock tests.', 'toys', 1000, 3),
  ('TEST-SOLDOUT', 'Sold Out Test Item', 'Never in stock. Used by stock tests.', 'toys', 500, 0)
) AS v(sku, name, description, category, price_cents, stock)
JOIN categories c ON c.slug = v.category
ON CONFLICT DO NOTHING;

\connect orders

CREATE TABLE IF NOT EXISTS orders (
  id uuid PRIMARY KEY,
  user_id uuid NOT NULL,
  email text NOT NULL,
  status text NOT NULL,
  payment_status text NOT NULL,
  subtotal_cents int NOT NULL,
  discount_cents int NOT NULL,
  shipping_cents int NOT NULL,
  total_cents int NOT NULL,
  currency text NOT NULL DEFAULT 'USD',
  coupon text,
  shipping_address jsonb NOT NULL,
  card_token text NOT NULL,
  reason text,
  carrier text,
  tracking_number text,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS orders_user_idx ON orders (user_id, created_at DESC);
CREATE TABLE IF NOT EXISTS order_items (
  order_id uuid NOT NULL REFERENCES orders(id),
  sku text NOT NULL,
  name text NOT NULL,
  quantity int NOT NULL,
  unit_price_cents int NOT NULL,
  line_total_cents int NOT NULL,
  PRIMARY KEY (order_id, sku)
);
CREATE TABLE IF NOT EXISTS payments (
  id uuid PRIMARY KEY,
  order_id uuid UNIQUE NOT NULL,
  amount_cents int NOT NULL,
  status text NOT NULL,
  card_token text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE IF NOT EXISTS coupons (
  code text PRIMARY KEY,
  percent_off int NOT NULL,
  min_subtotal_cents int NOT NULL DEFAULT 0,
  active boolean NOT NULL DEFAULT true
);
-- Not in the contract: keys of events already handled, so replays change nothing.
CREATE TABLE IF NOT EXISTS processed_events (
  key text PRIMARY KEY,
  at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO coupons (code, percent_off, min_subtotal_cents, active) VALUES
  ('WELCOME10', 10, 0, true),
  ('BIG20', 20, 10000, true),
  ('EXPIRED5', 5, 0, false)
ON CONFLICT DO NOTHING;
