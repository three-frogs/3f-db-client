CREATE TABLE orders (
  order_id INTEGER PRIMARY KEY,
  customer_name TEXT NOT NULL,
  total_amount NUMERIC NOT NULL,
  status TEXT NOT NULL,
  created_at TEXT NOT NULL
);
INSERT INTO orders VALUES
  (10482, '陈晓雨', 1280, '已完成', '2026-12-12 14:32'),
  (10481, 'Alex Morgan', 568, '处理中', '2026-12-12 14:16'),
  (10480, '李思远', 2490, '已完成', '2026-12-12 13:58'),
  (10479, 'Sarah Chen', 320, '已取消', '2026-12-12 13:41'),
  (10478, '王子豪', 899, '已完成', '2026-12-12 13:27'),
  (10477, 'Mina Park', 1780, '已完成', '2026-12-12 12:52');
CREATE VIEW order_summary AS
SELECT status, COUNT(*) AS order_count, SUM(total_amount) AS total_amount
FROM orders GROUP BY status;
