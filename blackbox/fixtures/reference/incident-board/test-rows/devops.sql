-- Local test rows for the reference Application's `devops` stand-in.
-- Distinct from the harness's shared rows: two open incidents and one closed.
INSERT INTO incidents (id, title, open, severity, reported_at) VALUES
  (201, 'Printer on fire', true, 2, '2026-12-01 09:00:00+00'),
  (202, 'Mail server down', true, 3, '2026-12-01 11:00:00+00'),
  (203, 'Closed old incident', false, 1, '2026-12-01 10:00:00+00');
