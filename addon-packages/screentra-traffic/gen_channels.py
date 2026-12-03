#!/usr/bin/env python3
"""Generate provider/src/channels.json (the provider's request -> channel table) and the network_egress part of
package/manifest.json from one list, so the two can never disagree.  Run after editing CHANNELS; commit both."""
import json, os, sys

IBI_BODY = {"draw": 1, "start": 0, "length": 1000, "search": {"value": "", "regex": False},
            "order": [{"column": 1, "dir": "asc"}], "columns": []}
ARCGIS = "where=1=1&outFields=*&returnGeometry=true"
PA_LAYERS = ["MajorRouteIncident", "OtherRouteIncident", "MajorRouteClosure", "OtherRouteClosure", "ActiveRoadwork",
             "TurnpikeActiveRoadwork", "TurnpikeIncidents", "TurnpikeClosures", "SpecialEvents"]
IBI_LAYERS = ["Incidents", "Closures", "Construction"]

def enum(values):
    return {"type": "enum", "values": values}

def ch(name, url, **kw):
    d = {"name": name, "url": url}
    d.update(kw)
    return d

CHANNELS = [
    ch("pa511_icons", "https://www.511pa.com/map/mapIcons/{layer}", params={"layer": enum(PA_LAYERS)}),
    ch("pa511_tooltip", "https://www.511pa.com/tooltip/{layer}/{id}?lang=en",
       params={"layer": enum(PA_LAYERS), "id": {"type": "string", "max_len": 64}}, cache_s=60, max_bytes=262144),
    ch("penndot_rcrs", "https://eventsdata.dot.pa.gov/liveEvents", secret={"slot": "penndot_rcrs", "as": "basic"}),
    ch("md_chart", "https://chart.maryland.gov/DataFeeds/GetIncidentJson"),
    ch("ny511", "https://511ny.org/api/getevents?format=json", secret={"slot": "ny511_api_key", "as": "query:key"}),
    ch("mb511", "https://services.arcgis.com/wjcPoefzjpzCgffS/ArcGIS/rest/services/Manitoba_511/FeatureServer/{layer}/query?" + ARCGIS + "&f=json",
       params={"layer": enum(["1", "2"])}),
    ch("sk511_list", "https://prod-sk.ibi511.com/List/GetData/traffic", method="POST", body=IBI_BODY),
    ch("sk511_icons", "https://prod-sk.ibi511.com/map/mapIcons/{layer}", params={"layer": enum(IBI_LAYERS)}),
]
for key, base in [("nb511", "prod-nb.ibi511.com"), ("ns511", "511.novascotia.ca"), ("nl511", "511nl.ca"),
                  ("pe511", "511.gov.pe.ca"), ("yt511", "prod-yt.ibi511.com")]:
    CHANNELS.append(ch(f"{key}_list", f"https://{base}/List/GetData/traffic", method="POST", body=IBI_BODY))
    CHANNELS.append(ch(f"{key}_icons", f"https://{base}/map/mapIcons/{{layer}}", params={"layer": enum(IBI_LAYERS)}))
CHANNELS += [
    ch("nwt_path", "https://drivenwt.ca/Home/GetJsonDataPath?installationIndex=0"),
    ch("nwt_data", "https://drivenwt.ca/Dynamic/{file}", params={"file": {"type": "string", "max_len": 160}}),
    ch("tn_waze", "https://spatial.tdot.tn.gov/arcgis/rest/services/WAZE/Waze_Smartway/MapServer/0/query?" + ARCGIS + "&resultRecordCount=2000&f=json"),
    ch("mt_iteris", "https://mt.cdn.iteris-atis.com/geojson/icons/metadata/{file}",
       params={"file": enum(["icons.construction.geojson", "icons.restrictions.geojson", "icons.events.geojson"])}),
    ch("sd_iteris", "https://sd.cdn.iteris-atis.com/geojson/icons/metadata/{file}",
       params={"file": enum(["icons.road-work.geojson", "icons.restriction.geojson", "icons.incidents-accidents.geojson"])}),
    ch("sc_iteris", "https://sc.cdn.iteris-atis.com/geojson/icons/metadata/{file}",
       params={"file": enum(["icons.construction.geojson", "icons.incident.geojson"])}),
    ch("al_algo", "https://api.algotraffic.com/v3.0/TrafficEvents?type={type}", params={"type": enum(["Crash", "RoadCondition", "Roadwork"])}),
    ch("ar_idrive", "https://layers.idrivearkansas.com/closures_points.geojson"),
    ch("ne511", "https://services.arcgis.com/8lRhdTsQyJpO52F1/arcgis/rest/services/CARS511_NE_Events_View/FeatureServer/0/query?" + ARCGIS + "&outSR=4326&f=json"),
    ch("wv511", "https://wv511.org/wsvc/gmap.asmx/buildEventsKMLc?nocache=1"),
    ch("ct_list", "https://ctroads.org/List/GetData/traffic?query={query}&lang=en-US", params={"query": {"type": "string", "max_len": 512}}),
    ch("ct_icons", "https://ctroads.org/map/mapIcons/{layer}", params={"layer": enum(["Closures", "Construction", "Incidents", "TransitIncidents"])}),
    ch("bc_open511", "https://api.open511.gov.bc.ca/events"),
]
WZDX = [
    ("nj", "https://smartworkzones.njit.edu/nj/wzdx"), ("de", "https://wzdx.e-dot.com/del_dot_feed_wzdx_v4.1.geojson"),
    ("ab", "https://511.alberta.ca/api/wzdx"), ("ut", "https://udottraffic.utah.gov/wzdx/udot/v40/data"),
    ("ia", "https://iowa-atms.cloud-q-free.com/api/rest/dataprism/wzdx/wzdxfeed"), ("wi", "https://511wi.gov/api/wzdx"),
    ("mn", "https://mn.carsprogram.org/carsapi_v1/api/wzdx"),
    ("ky", "https://storage.googleapis.com/kytc-its-2020-openrecords/public/feeds/WZDx/kytc_wzdx_v4.1.geojson"),
    ("id", "https://511.idaho.gov/api/wzdx"), ("in", "https://in.carsprogram.org/carsapi_v1/api/wzdx"),
    ("nc", "https://www.drivenc.gov/api/wzdx"), ("wa", "https://wzdx.wsdot.wa.gov/api/v4/WorkZoneFeed"),
    ("ms", "https://api.mdottraffic.com/prod/v3/data/wzdx"), ("nd", "https://travelfiles.dot.nd.gov/geojson_nc/wzdx_geojson.json"),
    ("az", "https://wzdxapi.aztech.org/construction"), ("mo", "https://traveler.modot.org/timconfig/feed/desktop/mo_wzdx.json"),
    ("ks", "https://kscars.kandrive.gov/carsapi_v1/api/wzdx"), ("on", "https://511on.ca/api/wzdx"),
    ("atx", "https://data.austintexas.gov/api/views/d9mm-cjw9/files/c5948bed-8e0a-4757-aee6-76f99589638b?filename=wzdx_atx.geojson"),
    ("ak", "https://511.alaska.gov/api/wzdx"), ("fl", "https://fl511.com/api/wzdx"), ("ga", "https://511ga.org/api/wzdx"),
    ("la", "https://wzdx.e-dot.com/la_dot_d_feed_wzdx_v4.1.geojson"), ("hi", "https://ai.blyncsy.io/wzdx/hidot/feed"),
    ("nne", "https://api.dx.ne-compass.com/wzdx-latest/"), ("qc", "https://quebec.gewi.com/wzdx/pull"),
]
CHANNELS += [ch(f"wzdx_{k}", u) for k, u in WZDX]
CHANNELS.append(ch("google_static_map",
    "https://maps.googleapis.com/maps/api/staticmap?center={center}&zoom=14&size=640x360&scale=2&maptype=roadmap&markers={markers}",
    params={"center": {"type": "string", "max_len": 64}, "markers": {"type": "string", "max_len": 128}},
    secret={"slot": "google_maps_static_api_key", "as": "query:key"}))

def manifest_channel(c):
    out = {"name": c["name"], "url": c["url"]}
    for k in ("method", "body", "params", "secret"):
        if k in c:
            out[k] = c[k]
    out["deliver"] = "raw"
    out["content_types"] = ["*/*"]
    # The core had no upstream cache; 1 s is the minimum (tooltips: 60 s, they are fetched hundreds at a time).
    out["cache_s"] = c.get("cache_s", 1)
    out["min_interval_s"] = 0
    # The core read at most 4 MiB per upstream response; the map image proxy allowed 8 MiB (4 MiB here).
    out["max_bytes"] = c.get("max_bytes", 4 * 1024 * 1024)
    out["redirects"] = "none"
    return out

here = os.path.dirname(os.path.abspath(__file__))
table = [{k: c[k] for k in ("name", "url", "method", "body", "secret") if k in c} for c in CHANNELS]
with open(os.path.join(here, "provider/src/channels.json"), "w") as f:
    json.dump(table, f, indent=1, sort_keys=True)
    f.write("\n")
mpath = os.path.join(here, "package/manifest.json")
manifest = json.load(open(mpath))
caps = [c for c in manifest["capabilities"] if c["kind"] != "network_egress"]
manifest["capabilities"] = [{"kind": "network_egress", "channels": [manifest_channel(c) for c in CHANNELS]}] + caps
with open(mpath, "w") as f:
    json.dump(manifest, f, indent=2)
    f.write("\n")
print(f"{len(CHANNELS)} egress channels", file=sys.stderr)
