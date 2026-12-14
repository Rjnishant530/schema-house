-- atlas:delimiter -- end

-- Keep "users"."created_at" when a row is updated.
CREATE FUNCTION "keep_created_at"() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  NEW.created_at := OLD.created_at;
  RETURN NEW;
END;
$$;
-- end

CREATE TRIGGER "users_keep_created_at" BEFORE UPDATE ON "users"
  FOR EACH ROW EXECUTE FUNCTION "keep_created_at"();
-- end
