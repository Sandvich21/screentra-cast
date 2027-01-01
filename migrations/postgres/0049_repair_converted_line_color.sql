-- Repair line widgets that 0048 converted with a missing color.
-- 0048 wrote #ffffff when color was absent. The old Line default, and the
-- label/hall-pass stroke, is black. 0048 left no conversion marker, and it
-- rewrote layout_revisions and approval snapshots in place, so those copies
-- no longer show the pre-conversion widget_type or missing color.
--
-- Discriminator: a surviving pre-conversion record that 0048 did not rewrite.
-- label_templates.options_json.legacy_label_snapshot still stores the original
-- widgets. Repair a live widget only when that snapshot shows the same widget
-- id as line/divider/rule/separator with a missing or empty color, and the
-- live row is now a Shape in line mode whose color is white (0048's fill) or
-- still empty. A snapshot that already stored white is left alone, so a
-- user-set white line is not changed.
--
-- Hall-pass templates, widget presets, page templates, layout revisions, and
-- approval snapshots have no unre-written pre-0048 copy. Those rows are not
-- rewritten here. Load-time conversion still fills a missing color with black.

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

CREATE OR REPLACE FUNCTION screentra_color_missing(raw text) RETURNS boolean AS $$
BEGIN
    RETURN raw IS NULL OR btrim(raw) = '';
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION screentra_color_is_white(raw text) RETURNS boolean AS $$
DECLARE
    v text;
BEGIN
    IF raw IS NULL THEN
        RETURN false;
    END IF;
    v := lower(btrim(raw));
    RETURN v IN ('#fff', '#ffffff', 'white', 'rgb(255,255,255)', 'rgba(255,255,255,1)', 'rgba(255, 255, 255, 1)');
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION screentra_snapshot_line_missing_color(widget jsonb) RETURNS boolean AS $$
DECLARE
    t text;
    color text;
BEGIN
    IF widget IS NULL OR jsonb_typeof(widget) <> 'object' THEN
        RETURN false;
    END IF;
    t := lower(COALESCE(widget->>'widget_type', widget->>'type', ''));
    IF t NOT IN ('line', 'divider', 'rule', 'separator') THEN
        RETURN false;
    END IF;
    color := widget->'props'->>'color';
    RETURN screentra_color_missing(color);
END;
$$ LANGUAGE plpgsql;

UPDATE widgets w
   SET props = (
        screentra_json_object(w.props) || jsonb_build_object('color', '#000000')
   )::text
  FROM label_templates lt
 WHERE w.layout_id = lt.layout_id
   AND lower(w.widget_type) = 'rectangle'
   AND (
        screentra_json_object(w.props)->>'shape_mode' = 'line'
        OR screentra_json_object(w.props)->>'shape' = 'line'
   )
   AND (
        screentra_color_missing(screentra_json_object(w.props)->>'color')
        OR screentra_color_is_white(screentra_json_object(w.props)->>'color')
   )
   AND EXISTS (
        SELECT 1
          FROM jsonb_array_elements(
                CASE
                    WHEN jsonb_typeof(screentra_json_object(lt.options_json)->'legacy_label_snapshot'->'widgets') = 'array'
                    THEN screentra_json_object(lt.options_json)->'legacy_label_snapshot'->'widgets'
                    ELSE '[]'::jsonb
                END
          ) AS snap(widget)
         WHERE snap.widget->>'id' = w.id
           AND screentra_snapshot_line_missing_color(snap.widget)
   );

DROP FUNCTION IF EXISTS screentra_snapshot_line_missing_color(jsonb);
DROP FUNCTION IF EXISTS screentra_color_is_white(text);
DROP FUNCTION IF EXISTS screentra_color_missing(text);
DROP FUNCTION IF EXISTS screentra_json_object(text);
