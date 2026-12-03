//! Typed views of the NWS payloads.  Only the fields the normaliser reads are materialised; everything
//! else (geometry, long descriptions, …) is skipped while parsing, which keeps the provider well inside its
//! fuel budget.  Every field is *lenient*: a value of an unexpected JSON type reads as "absent", exactly as
//! the core's `Value::as_str()` / `as_f64()` / `as_bool()` calls behaved.

use serde::de::{self, Deserializer, IgnoredAny, Visitor};
use serde::Deserialize;
use std::fmt;

// Lenient scalars: a value of another JSON type reads as `None`.

/// `.0` is the string (if it was one); `.1` records that the key was present at all (any type, even
/// `null`), which matters where the core chained `get(a).or_else(|| get(b))`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Str(pub Option<String>, pub bool);
impl Str {
    pub fn present(&self) -> Option<&Str> {
        self.1.then_some(self)
    }
}
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Num(pub Option<f64>);
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bool(pub Option<bool>);

struct Any<T>(std::marker::PhantomData<T>);

trait FromAny: Sized {
    fn from_bool(_: bool) -> Option<Self> { None }
    fn from_f64(_: f64) -> Option<Self> { None }
    fn from_str(_: &str) -> Option<Self> { None }
}
impl FromAny for String { fn from_str(v: &str) -> Option<Self> { Some(v.to_string()) } }
impl FromAny for f64 { fn from_f64(v: f64) -> Option<Self> { Some(v) } }
impl FromAny for bool { fn from_bool(v: bool) -> Option<Self> { Some(v) } }

impl<'de, T: FromAny> Visitor<'de> for Any<T> {
    type Value = Option<T>;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("any JSON value") }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Option<T>, E> { Ok(T::from_bool(v)) }
    // serde_json's `as_f64` accepts every JSON number.
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Option<T>, E> { Ok(T::from_f64(v as f64)) }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Option<T>, E> { Ok(T::from_f64(v as f64)) }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Option<T>, E> { Ok(T::from_f64(v)) }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Option<T>, E> { Ok(T::from_str(v)) }
    fn visit_unit<E: de::Error>(self) -> Result<Option<T>, E> { Ok(None) }
    fn visit_none<E: de::Error>(self) -> Result<Option<T>, E> { Ok(None) }
    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Option<T>, D::Error> { d.deserialize_any(self) }
    fn visit_seq<A: de::SeqAccess<'de>>(self, mut a: A) -> Result<Option<T>, A::Error> {
        while a.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }
    fn visit_map<A: de::MapAccess<'de>>(self, mut a: A) -> Result<Option<T>, A::Error> {
        while a.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(None)
    }
}

impl<'de> Deserialize<'de> for Str {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> { Ok(Str(d.deserialize_any(Any::<String>(Default::default()))?, true)) }
}
impl<'de> Deserialize<'de> for Num {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> { Ok(Num(d.deserialize_any(Any::<f64>(Default::default()))?)) }
}
impl<'de> Deserialize<'de> for Bool {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> { Ok(Bool(d.deserialize_any(Any::<bool>(Default::default()))?)) }
}

/// A sub-object that may be missing or of the wrong type (then it reads as its default).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Obj<T>(pub T);
impl<'de, T: Deserialize<'de> + Default> Deserialize<'de> for Obj<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // Buffering is avoided: an object is parsed as T, anything else is skipped.
        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de> + Default> Visitor<'de> for V<T> {
            type Value = T;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("any JSON value") }
            fn visit_map<A: de::MapAccess<'de>>(self, a: A) -> Result<T, A::Error> { T::deserialize(de::value::MapAccessDeserializer::new(a)) }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut a: A) -> Result<T, A::Error> { while a.next_element::<IgnoredAny>()?.is_some() {} Ok(T::default()) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<T, E> { Ok(T::default()) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<T, E> { Ok(T::default()) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<T, E> { Ok(T::default()) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<T, E> { Ok(T::default()) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<T, E> { Ok(T::default()) }
            fn visit_unit<E: de::Error>(self) -> Result<T, E> { Ok(T::default()) }
            fn visit_none<E: de::Error>(self) -> Result<T, E> { Ok(T::default()) }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<T, D::Error> { d.deserialize_any(self) }
        }
        Ok(Obj(d.deserialize_any(V::<T>(Default::default()))?))
    }
}

/// An array that may be missing or of the wrong type (`None` then, like `as_array()`); elements are T.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct List<T>(pub Option<Vec<T>>);
impl<'de, T: Deserialize<'de>> Deserialize<'de> for List<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = Option<Vec<T>>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("any JSON value") }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(x) = a.next_element::<T>()? {
                    out.push(x);
                }
                Ok(Some(out))
            }
            fn visit_map<A: de::MapAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> { while a.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {} Ok(None) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(None) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(None) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(None) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(None) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(None) }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> { d.deserialize_any(self) }
        }
        Ok(List(d.deserialize_any(V::<T>(Default::default()))?))
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct Pop {
    #[serde(default)]
    pub value: Num,
}

/// One NWS forecast period (12-hour or hourly).
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[allow(non_snake_case)]
pub struct Period {
    #[serde(default)]
    pub startTime: Str,
    #[serde(default)]
    pub endTime: Str,
    #[serde(default)]
    pub isDaytime: Bool,
    #[serde(default)]
    pub temperature: Num,
    #[serde(default)]
    pub windSpeed: Str,
    #[serde(default)]
    pub shortForecast: Str,
    #[serde(default)]
    pub probabilityOfPrecipitation: Obj<Pop>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[allow(non_snake_case)]
pub struct PointsProps {
    #[serde(default)]
    pub forecast: Str,
    #[serde(default)]
    pub forecastHourly: Str,
    #[serde(default)]
    pub timeZone: Str,
}
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Points {
    #[serde(default)]
    pub properties: Obj<PointsProps>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PeriodsProps {
    #[serde(default)]
    pub periods: List<Obj<Period>>,
}
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Periods {
    #[serde(default)]
    pub properties: Obj<PeriodsProps>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct AlertProps {
    #[serde(default)]
    pub event: Str,
    #[serde(default)]
    pub onset: Str,
    #[serde(default)]
    pub effective: Str,
    #[serde(default)]
    pub ends: Str,
    #[serde(default)]
    pub expires: Str,
}
/// `properties` is optional per feature (`feature.get("properties")` in the core: a feature without it
/// is skipped), so it is kept as an Option of a lenient object.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct Feature {
    #[serde(default)]
    pub properties: Option<Obj<AlertProps>>,
}
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Alerts {
    #[serde(default)]
    pub features: List<Obj<Feature>>,
}
