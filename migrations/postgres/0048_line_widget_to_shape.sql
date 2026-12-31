-- Convert stored Line widgets onto the Shape element in line mode.
-- Position is unchanged. Color is kept; a missing color becomes white so
-- converted layout lines match the old Line widget default. shape_mode and
-- shape are set to line so layout, label, and widget-template renderers agree.

CREATE OR REPLACE FUNCTION screentra_line_props(raw text) RETURNS text AS $$
DECLARE
    p jsonb;
BEGIN
    BEGIN
        p := COALESCE(NULLIF(btrim(raw), ''), '{}')::jsonb;
    EXCEPTION WHEN others THEN
        p := '{}'::jsonb;
    END;
    IF jsonb_typeof(p) <> 'object' THEN
        p := '{}'::jsonb;
    END IF;
    p := p || jsonb_build_object('shape_mode', 'line', 'shape', 'line');
    IF COALESCE(p->>'line_orientation', '') = '' THEN
        p := p || jsonb_build_object('line_orientation', 'horizontal');
    END IF;
    IF COALESCE(p->>'color', '') = '' THEN
        p := p || jsonb_build_object('color', '#ffffff');
    END IF;
    IF p->'line_thickness' IS NULL THEN
        p := p || jsonb_build_object('line_thickness', 3);
    END IF;
    RETURN p::text;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION screentra_convert_line_widget(w jsonb) RETURNS jsonb AS $$
DECLARE
    t text;
BEGIN
    IF w IS NULL OR jsonb_typeof(w) <> 'object' THEN
        RETURN w;
    END IF;
    t := lower(COALESCE(w->>'widget_type', w->>'type', ''));
    IF t NOT IN ('line', 'divider', 'rule', 'separator') THEN
        RETURN w;
    END IF;
    w := w || jsonb_build_object(
        'widget_type', 'rectangle',
        'props', screentra_line_props(COALESCE(w->'props', '{}'::jsonb)::text)::jsonb
    );
    IF w ? 'type' THEN
        w := w || jsonb_build_object('type', 'rectangle');
    END IF;
    RETURN w;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION screentra_convert_line_widget_array(raw text) RETURNS text AS $$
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
    SELECT COALESCE(jsonb_agg(screentra_convert_line_widget(elem) ORDER BY ord), '[]'::jsonb)
      INTO arr
      FROM jsonb_array_elements(arr) WITH ORDINALITY AS t(elem, ord);
    RETURN arr::text;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION screentra_convert_line_layout_json(raw text) RETURNS text AS $$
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
        doc := jsonb_set(doc, '{widgets}', screentra_convert_line_widget_array((doc->'widgets')::text)::jsonb);
    END IF;
    IF jsonb_typeof(doc->'idle_widgets') = 'array' THEN
        doc := jsonb_set(doc, '{idle_widgets}', screentra_convert_line_widget_array((doc->'idle_widgets')::text)::jsonb);
    END IF;
    IF jsonb_typeof(doc->'template_elements') = 'array' THEN
        doc := jsonb_set(doc, '{template_elements}', screentra_convert_line_widget_array((doc->'template_elements')::text)::jsonb);
    END IF;
    RETURN doc::text;
END;
$$ LANGUAGE plpgsql;

UPDATE widgets
   SET widget_type = 'rectangle',
       props = screentra_line_props(props)
 WHERE lower(widget_type) IN ('line', 'divider', 'rule', 'separator');

UPDATE hall_pass_templates
   SET widgets_json = screentra_convert_line_widget_array(widgets_json),
       idle_widgets_json = screentra_convert_line_widget_array(idle_widgets_json);

UPDATE templates
   SET layout_json = screentra_convert_line_layout_json(layout_json);

UPDATE widget_presets
   SET props_json = screentra_convert_line_layout_json(props_json);

UPDATE layout_revisions
   SET snapshot = screentra_convert_line_layout_json(snapshot);

UPDATE layout_approval_requests
   SET revision_snapshot = screentra_convert_line_layout_json(revision_snapshot::text)::jsonb;

DROP FUNCTION IF EXISTS screentra_convert_line_layout_json(text);
DROP FUNCTION IF EXISTS screentra_convert_line_widget_array(text);
DROP FUNCTION IF EXISTS screentra_convert_line_widget(jsonb);
DROP FUNCTION IF EXISTS screentra_line_props(text);
