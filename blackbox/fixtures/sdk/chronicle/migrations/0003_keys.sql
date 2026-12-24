CREATE TABLE instants (id timestamp PRIMARY KEY, label text);
--> statement-breakpoint
CREATE TABLE amounts (id numeric PRIMARY KEY, label text);
--> statement-breakpoint
CREATE TABLE tokens (id uuid PRIMARY KEY, label text);
--> statement-breakpoint
CREATE TABLE vectors (id numeric[] PRIMARY KEY, label text);
--> statement-breakpoint
CREATE TABLE documents (id jsonb PRIMARY KEY, label text);
--> statement-breakpoint
CREATE TABLE public.labels (id integer PRIMARY KEY, label text);
--> statement-breakpoint
CREATE TABLE archive.labels (id integer PRIMARY KEY, label text);
