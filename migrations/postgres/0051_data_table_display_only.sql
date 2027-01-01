-- Convert stored Data-table display widgets onto Data table with Display only.
-- Interactive Data-table widgets already persist as data-table-display with
-- editable true; those keep editing and get display_only false.
-- Read-only display widgets get display_only true and editable false.
-- widget_type stays data-table-display so older players and the cached
-- renderer keep drawing the same sheet. Styling and column props are kept.

CREATE OR REPLACE FUNCTION screentra_json_object(raw text) RETURNS jsonb AS $$
DECLARE
    parsed jsonb;
BEGIN
    BEGIN
        parsed := COALESCE(NULLIF(btrim(raw), ''), '{}')::jsonb;
    EXCEPTION WHEN others THEN
        RETURN '{}'::jsonb;
    END;
    IF jsonb_typeof(parsed) <> 'object' THEN
        RETURN '{}'::jsonb;
    END IF;
    RETURN parsed;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION screentra_data_table_display_only_props(raw text) RETURNS text AS $$
DECLARE
    p jsonb;
    editable boolean;
BEGIN
    p := screentra_json_object(raw);
    editable := COALESCE((p->>'editable') IN ('true', 't', '1'), false);
    IF editable AND COALESCE((p->>'display_only') IN ('true', 't', '1'), false) IS NOT TRUE THEN
        p := p || jsonb_build_object('display_only', false, 'editable', true);
    ELSE
        p := p || jsonb_build_object('display_only', true, 'editable', false);
    END IF;
    RETURN p::text;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION screentra_convert_data_table_widget(w jsonb) RETURNS jsonb AS $$
DECLARE
    t text;
BEGIN
    IF w IS NULL OR jsonb_typeof(w) <> 'object' THEN
        RETURN w;
    END IF;
    t := lower(COALESCE(w->>'widget_type', w->>'type', ''));
    IF t <> 'data-table-display' THEN
        RETURN w;
    END IF;
    w := w || jsonb_build_object(
        'props', screentra_data_table_display_only_props(COALESCE(w->'props', '{}'::jsonb)::text)::jsonb
    );
    RETURN w;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION screentra_convert_data_table_widget_array(raw text) RETURNS text AS $$
DECLARE
    arr jsonb;
BEGIN
    BEGIN
        arr := COALESCE(NULLIF(btrim(raw), ''), '[]')::jsonb;
    EXCEPTION WHEN others THEN
        RETURN raw;
    END;
    IF jsonb_typeof(arr) <> 'array' THEN
        RETURN raw;
    END IF;
    SELECT COALESCE(jsonb_agg(screentra_convert_data_table_widget(elem) ORDER BY ord), '[]'::jsonb)
      INTO arr
      FROM jsonb_array_elements(arr) WITH ORDINALITY AS t(elem, ord);
    RETURN arr::text;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION screentra_convert_data_table_layout_json(raw text) RETURNS text AS $$
DECLARE
    doc jsonb;
BEGIN
    BEGIN
        doc := COALESCE(NULLIF(btrim(raw), ''), '{}')::jsonb;
    EXCEPTION WHEN others THEN
        RETURN raw;
    END;
    IF jsonb_typeof(doc) <> 'object' THEN
        RETURN raw;
    END IF;
    IF jsonb_typeof(doc->'widgets') = 'array' THEN
        doc := jsonb_set(doc, '{widgets}', screentra_convert_data_table_widget_array((doc->'widgets')::text)::jsonb);
    END IF;
    IF jsonb_typeof(doc->'idle_widgets') = 'array' THEN
        doc := jsonb_set(doc, '{idle_widgets}', screentra_convert_data_table_widget_array((doc->'idle_widgets')::text)::jsonb);
    END IF;
    RETURN doc::text;
END;
$$ LANGUAGE plpgsql;

UPDATE widgets
   SET props = screentra_data_table_display_only_props(props)
 WHERE lower(widget_type) = 'data-table-display';

UPDATE templates
   SET layout_json = screentra_convert_data_table_layout_json(layout_json);

UPDATE layout_revisions
   SET snapshot = screentra_convert_data_table_layout_json(snapshot);

UPDATE layout_approval_requests
   SET revision_snapshot = screentra_convert_data_table_layout_json(revision_snapshot::text)::jsonb;

DROP FUNCTION IF EXISTS screentra_convert_data_table_layout_json(text);
DROP FUNCTION IF EXISTS screentra_convert_data_table_widget_array(text);
DROP FUNCTION IF EXISTS screentra_convert_data_table_widget(jsonb);
DROP FUNCTION IF EXISTS screentra_data_table_display_only_props(text);
DROP FUNCTION IF EXISTS screentra_json_object(text);
