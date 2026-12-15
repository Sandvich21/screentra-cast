-- Natural text order for the data-table grid (Laptop 2 before Laptop 10).
-- Sorting is a view: this function does not change stored rows.

CREATE OR REPLACE FUNCTION data_natural_key(raw text) RETURNS text
LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE AS $$
DECLARE
    s text := lower(coalesce(raw, ''));
    out text := '';
    i int := 1;
    n int := char_length(s);
    digits text;
BEGIN
    WHILE i <= n LOOP
        IF substr(s, i, 1) ~ '[0-9]' THEN
            digits := '';
            WHILE i <= n AND substr(s, i, 1) ~ '[0-9]' LOOP
                digits := digits || substr(s, i, 1);
                i := i + 1;
            END LOOP;
            out := out || lpad(digits, 12, '0');
        ELSE
            out := out || substr(s, i, 1);
            i := i + 1;
        END IF;
    END LOOP;
    RETURN out;
END;
$$;
