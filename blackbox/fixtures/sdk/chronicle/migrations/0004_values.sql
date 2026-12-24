INSERT INTO instants VALUES ('2026-05-01 10:20:30.120', 'target'), ('2026-05-01 10:20:30.121', 'other');
--> statement-breakpoint
INSERT INTO amounts VALUES (9007199254740993.5000, 'target'), (9007199254740993.5001, 'other');
--> statement-breakpoint
INSERT INTO tokens VALUES ('7abc1234-0000-4000-8000-000000000001', 'target'), ('7abc1234-0000-4000-8000-000000000002', 'other');
--> statement-breakpoint
INSERT INTO vectors VALUES (ARRAY[1.00,2.50], 'target'), (ARRAY[2.50,1.00], 'other');
--> statement-breakpoint
INSERT INTO documents VALUES ('{"a":1,"b":[2,null]}', 'target'), ('{"a":1,"b":[null,2]}', 'other');
--> statement-breakpoint
INSERT INTO documents VALUES
  ('null', 'json-null'), ('"null"', 'string-null'),
  ('7', 'number-seven'), ('"7"', 'string-seven'),
  ('true', 'boolean-true'), ('"true"', 'string-true'),
  ('false', 'boolean-false'), ('"false"', 'string-false');
--> statement-breakpoint
INSERT INTO archive.labels VALUES (1, 'archive');
--> statement-breakpoint
INSERT INTO public.labels VALUES (1, 'public');
