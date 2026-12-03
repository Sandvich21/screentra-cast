/*
 * Default traffic card of the screentra.traffic add-on (Phase 4): the body of the `traffic` branch of
 * buildWidgetHTML in static/js/player.js @ addon-revamp/phase3, verbatim (lines between the markers), wrapped in
 * a function.  Used when a traffic widget has no template_elements.
 */
function ripleyTrafficCardHTML(p) {
  var html = '';
  // ---- begin verbatim player.js traffic branch ----
    var trafficAllEvents = Array.isArray(p._traffic_data && p._traffic_data.events) ? p._traffic_data.events : [];
    var trafficDefaultKey = p.traffic_variable || 'traffic_summary';
    var trafficEvents = trafficDefaultKey === 'traffic_crashes_closures'
      ? trafficAllEvents.filter(function(event){ return event.category === 'crash' || event.category === 'closure'; })
      : trafficAllEvents;
    var trafficLimit = Math.max(1, Math.min(10, Number(p.max_events) || 3));
    var trafficDefaultValue = ripleyTrafficVariableText(p, trafficDefaultKey);
    var trafficDefaultHtml = trafficEvents.length || p.hide_if_empty === false
      ? '<div class="traffic-default-variable" style="font-size:1.15em;font-weight:700;margin-top:.35rem;">' + ripleyTplEsc(trafficDefaultValue) + '</div>'
      : '';
    var trafficRows = trafficEvents.slice(0, trafficLimit).map(function(event) {
      return '<div style="padding:.35rem 0;border-bottom:1px solid rgba(148,163,184,.25);"><b>' + ripleyTplEsc(event.category || 'Event') + '</b> · ' + ripleyTplEsc(event.road || 'Road') + ' ' + ripleyTplEsc(event.direction || '') + '<br><small>' + ripleyTplEsc(event.description || '') + '</small></div>';
    }).join('');
    html += '<div style="width:100%;height:100%;box-sizing:border-box;overflow:hidden;padding:.6rem;color:#fff;background:rgba(30,41,59,.55);font-family:system-ui,sans-serif;"><div style="font-weight:700;">🚧 ' + ripleyTplEsc(p.area_label || 'Traffic') + '</div>' + trafficDefaultHtml + '<div style="font-size:.85em;margin-top:.4rem;">' + (trafficRows || (p.hide_if_empty !== false ? '' : '<div>No active traffic events</div>')) + '</div></div>';
  // ---- end verbatim player.js traffic branch ----
  return html;
}
