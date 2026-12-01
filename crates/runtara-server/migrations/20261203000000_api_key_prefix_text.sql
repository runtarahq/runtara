-- A key's listed prefix is its real leading characters, `rt_<tenant>_` and the
-- start of its random part, which are longer than twelve.
ALTER TABLE api_keys ALTER COLUMN key_prefix TYPE TEXT;
