CREATE TABLE "notes" (
	"id" serial PRIMARY KEY NOT NULL,
	"incident_id" integer NOT NULL,
	"body" text NOT NULL
);
