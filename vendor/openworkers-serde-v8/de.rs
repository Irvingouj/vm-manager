// Copyright 2018-2025 the Deno authors. MIT license.

use std::cell::Cell;
use std::rc::Rc;

use serde::Deserialize;
use serde::de::SeqAccess as _;
use serde::de::Visitor;
use serde::de::{self};

use crate::AnyValue;
use crate::BigInt;
use crate::ByteString;
use crate::DetachedBuffer;
use crate::JsBuffer;
use crate::StringOrBuffer;
use crate::U16String;
use crate::error::Error;
use crate::error::Result;
use crate::keys::KeyCache;
use crate::keys::v8_struct_key;
use crate::magic;
use crate::magic::transl8::FromV8;
use crate::magic::transl8::MagicType;
use crate::magic::transl8::visit_magic;
use crate::payload::ValueType;

/// An array's `length` as the array itself reports it. The Rust binding's
/// `Array::length` answers `0` when the read throws; this asks the property
/// itself so that a Proxy's trap (or a getter) is `PendingException`.
fn array_length(scope: &mut v8::PinScope, array: v8::Local<v8::Array>) -> Result<u32> {
    let key = v8::String::new(scope, "length").unwrap();
    let value = array.get(scope, key.into()).ok_or(Error::PendingException)?;
    value.uint32_value(scope).ok_or(Error::PendingException)
}

/// The most values one conversion may read: elements, properties and what is
/// nested in them, counted together (blackbox/CONTRACT.md, "A value the host
/// reads whole"). Past it the conversion fails and nothing of the value is
/// kept.
pub const MAX_VALUES: usize = 65_536;

/// The most bytes of one string a conversion may copy: the request's 64 MiB of
/// buffers, the same bound a text a native reads has (blackbox/CONTRACT.md,
/// "Bounds decided before the allocation": "a text it is to encode or hash is
/// at most the same 64 MiB"). Decided from the V8 string's length, before the
/// copy to the host.
pub const MAX_STRING_BYTES: usize = 64 * 1024 * 1024;

/// One conversion's count of the values it has read, shared by every container
/// in it.
#[derive(Clone, Default)]
struct Values(Rc<Cell<usize>>);

impl Values {
    /// How many more values this conversion may read.
    fn remaining(&self) -> usize {
        MAX_VALUES.saturating_sub(self.0.get())
    }

    /// One more value, or the error that stops the conversion. Checked before
    /// the value is read, so nothing past the bound is kept.
    fn take(&self) -> Result<()> {
        let next = self.0.get() + 1;

        if next > MAX_VALUES {
            return Err(Error::ValueLimit(MAX_VALUES));
        }

        self.0.set(next);

        Ok(())
    }
}

/// How many containers a value can sit in. A cycle, or a chain built to be deep,
/// ends here with an error instead of overflowing the stack. serde_json stops
/// at the same depth.
const MAX_DEPTH: u32 = 128;

pub struct Deserializer<'b, 's, 'i> {
    input: v8::Local<'s, v8::Value>,
    scope: &'b mut v8::PinScope<'s, 'i>,
    _key_cache: Option<&'b mut KeyCache>,
    /// How many containers hold `input`
    depth: u32,
    /// How many values this conversion has read, all containers together
    values: Values,
}

impl<'b, 's, 'i> Deserializer<'b, 's, 'i> {
    fn new(
        scope: &'b mut v8::PinScope<'s, 'i>,
        input: v8::Local<'s, v8::Value>,
        key_cache: Option<&'b mut KeyCache>,
        values: Values,
    ) -> Self {
        Deserializer {
            input,
            scope,
            _key_cache: key_cache,
            depth: 0,
            values,
        }
    }

    /// A deserializer for a value inside a container: `depth` counts that container
    fn inside(
        scope: &'b mut v8::PinScope<'s, 'i>,
        input: v8::Local<'s, v8::Value>,
        depth: u32,
        values: &Values,
    ) -> Self {
        Deserializer {
            input,
            scope,
            _key_cache: None,
            depth,
            values: values.clone(),
        }
    }

    /// The depth of the values `input` holds, or an error past the limit
    fn enter(&self) -> Result<u32> {
        let depth = self.depth + 1;

        if depth > MAX_DEPTH {
            return Err(Error::DepthLimit(MAX_DEPTH));
        }

        Ok(depth)
    }
}

// from_v8 deserializes a v8::Value into a Deserializable / rust struct
pub fn from_v8<'de, 'b, 's, 'i, T>(
    scope: &'b mut v8::PinScope<'s, 'i>,
    input: v8::Local<'s, v8::Value>,
) -> Result<T>
where
    T: Deserialize<'de>,
{
    let values = Values::default();
    values.take()?;
    let mut deserializer = Deserializer::new(scope, input, None, values);
    let t = T::deserialize(&mut deserializer)?;
    Ok(t)
}

/// Deserialize from V8 with relaxed lifetime constraints.
///
/// This is useful in V8 callbacks where the scope and value have different
/// static lifetimes but are both valid for the duration of the callback.
///
/// # Safety
/// The caller must ensure that both `scope` and `input` remain valid for
/// the duration of this call. This is always true inside V8 callbacks.
pub fn from_v8_any<'de, T>(scope: &mut v8::PinScope, input: v8::Local<v8::Value>) -> Result<T>
where
    T: Deserialize<'de>,
{
    // Safety: In a V8 callback, both scope and values are valid for the
    // callback's duration. The lifetime mismatch is an artifact of how
    // V8 exposes callback arguments vs scope.
    unsafe {
        let scope: &mut v8::PinScope<'_, '_> = std::mem::transmute(scope);
        let input: v8::Local<'_, v8::Value> = std::mem::transmute(input);
        let values = Values::default();
        values.take()?;
        let mut deserializer = Deserializer::new(scope, input, None, values);
        let t = T::deserialize(&mut deserializer)?;
        Ok(t)
    }
}

// like from_v8 except accepts a KeyCache to optimize struct key decoding
pub fn from_v8_cached<'de, 'b, 's, 'i, T>(
    scope: &'b mut v8::PinScope<'s, 'i>,
    input: v8::Local<'s, v8::Value>,
    key_cache: &mut KeyCache,
) -> Result<T>
where
    T: Deserialize<'de>,
{
    let values = Values::default();
    values.take()?;
    let mut deserializer = Deserializer::new(scope, input, Some(key_cache), values);
    let t = T::deserialize(&mut deserializer)?;
    Ok(t)
}

macro_rules! deserialize_signed {
    ($dmethod:ident, $vmethod:ident, $t:tt) => {
        fn $dmethod<V>(self, visitor: V) -> Result<V::Value>
        where
            V: Visitor<'de>,
        {
            visitor.$vmethod(
                if let Ok(x) = v8::Local::<v8::Number>::try_from(self.input) {
                    x.value() as $t
                } else if let Ok(x) = v8::Local::<v8::BigInt>::try_from(self.input) {
                    x.i64_value().0 as $t
                } else {
                    return Err(Error::ExpectedInteger(self.input.type_repr()));
                },
            )
        }
    };
}

macro_rules! deserialize_unsigned {
    ($dmethod:ident, $vmethod:ident, $t:tt) => {
        fn $dmethod<V>(self, visitor: V) -> Result<V::Value>
        where
            V: Visitor<'de>,
        {
            visitor.$vmethod(
                if let Ok(x) = v8::Local::<v8::Number>::try_from(self.input) {
                    x.value() as $t
                } else if let Ok(x) = v8::Local::<v8::BigInt>::try_from(self.input) {
                    x.u64_value().0 as $t
                } else {
                    return Err(Error::ExpectedInteger(self.input.type_repr()));
                },
            )
        }
    };
}

impl<'de> de::Deserializer<'de> for &'_ mut Deserializer<'_, '_, '_> {
    type Error = Error;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        match ValueType::from_v8(self.input) {
            Some(ValueType::Null) => self.deserialize_unit(visitor),
            Some(ValueType::Bool) => self.deserialize_bool(visitor),
            // Handle floats & ints separately to work with loosely-typed serde_json
            Some(ValueType::Number) => {
                if self.input.is_uint32() {
                    self.deserialize_u32(visitor)
                } else if self.input.is_int32() {
                    self.deserialize_i32(visitor)
                } else {
                    self.deserialize_f64(visitor)
                }
            }
            Some(ValueType::BigInt) => Err(Error::UnsupportedType),
            Some(ValueType::String) => self.deserialize_string(visitor),
            Some(ValueType::Array) => self.deserialize_seq(visitor),
            Some(ValueType::Object) => self.deserialize_map(visitor),
            // Map to Vec<u8> when deserialized via deserialize_any
            // e.g: for untagged enums or StringOrBuffer
            Some(ValueType::ArrayBufferView | ValueType::ArrayBuffer) => {
                magic::v8slice::V8Slice::from_v8(&mut *self.scope, self.input)
                    .and_then(|zb| visitor.visit_byte_buf(Vec::from(&*zb)))
            }
            // A symbol, or something else no deserializer has a type for
            None => Err(Error::UnsupportedType),
        }
    }

    fn deserialize_bool<V>(self, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        // Relaxed typechecking, will map all non-true vals to false
        visitor.visit_bool(self.input.is_true())
    }

    // signed
    deserialize_signed!(deserialize_i8, visit_i8, i8);
    deserialize_signed!(deserialize_i16, visit_i16, i16);
    deserialize_signed!(deserialize_i32, visit_i32, i32);
    deserialize_signed!(deserialize_i64, visit_i64, i64);
    // unsigned
    deserialize_unsigned!(deserialize_u8, visit_u8, u8);
    deserialize_unsigned!(deserialize_u16, visit_u16, u16);
    deserialize_unsigned!(deserialize_u32, visit_u32, u32);
    deserialize_unsigned!(deserialize_u64, visit_u64, u64);

    fn deserialize_f32<V>(self, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        self.deserialize_f64(visitor)
    }
    fn deserialize_f64<V>(self, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        visitor.visit_f64(
            if let Ok(x) = v8::Local::<v8::Number>::try_from(self.input) {
                x.value()
            } else if let Ok(x) = v8::Local::<v8::BigInt>::try_from(self.input) {
                bigint_to_f64(x)
            } else {
                return Err(Error::ExpectedNumber(self.input.type_repr()));
            },
        )
    }

    fn deserialize_char<V>(self, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        self.deserialize_str(visitor)
    }

    fn deserialize_str<V>(self, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        self.deserialize_string(visitor)
    }

    fn deserialize_string<V>(self, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        if self.input.is_string() || self.input.is_string_object() {
            // A `String` object's `toString`/`valueOf`/`Symbol.toPrimitive` is
            // the guest's code: when it throws, its exception is pending and is
            // the answer, as it is (blackbox/CONTRACT.md, "Arguments").
            let Some(v8_string) = self.input.to_string(self.scope) else {
                return Err(Error::PendingException);
            };
            // A string larger than the request's text bound is refused before
            // it is copied to the host (the conversion keeps nothing of it).
            if v8_string.utf8_length(self.scope) > MAX_STRING_BYTES {
                return Err(Error::StringLimit(MAX_STRING_BYTES));
            }
            let string = to_utf8(v8_string, self.scope);
            visitor.visit_string(string)
        } else {
            Err(Error::ExpectedString(self.input.type_repr()))
        }
    }

    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        if self.input.is_null_or_undefined() {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_unit<V>(self, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V>(self, _name: &'static str, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        self.deserialize_unit(visitor)
    }

    // As is done here, serializers are encouraged to treat newtype structs as
    // insignificant wrappers around the data they contain. That means not
    // parsing anything other than the contained value.
    fn deserialize_newtype_struct<V>(self, _name: &'static str, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V>(self, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        let depth = self.enter()?;
        let arr = v8::Local::<v8::Array>::try_from(self.input)
            .map_err(|_| Error::ExpectedArray(self.input.type_repr()))?;
        // An array's length is a property read like any other: a Proxy's
        // `length` trap (or a getter) can throw, and that exception is the
        // answer (blackbox/CONTRACT.md, "Arguments").
        let length = array_length(self.scope, arr)?;
        visitor.visit_seq(SeqAccess::new(
            arr.into(),
            self.scope,
            0..length,
            depth,
            &self.values,
        ))
    }

    // Like deserialize_seq except it prefers tuple's length over input array's length
    fn deserialize_tuple<V>(self, len: usize, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        let depth = self.enter()?;
        let obj = v8::Local::<v8::Object>::try_from(self.input)
            .map_err(|_| Error::ExpectedObject(self.input.type_repr()))?;
        if let Ok(array) = v8::Local::<v8::Array>::try_from(obj) {
            // If the obj is an array fail if it's length differs from the tuple length
            let array_len = array_length(self.scope, array)? as usize;
            if array_len != len {
                return Err(Error::LengthMismatch(array_len, len));
            }
        }
        visitor.visit_seq(SeqAccess::new(
            obj,
            self.scope,
            0..len as u32,
            depth,
            &self.values,
        ))
    }

    // Tuple structs look just like sequences in JSON.
    fn deserialize_tuple_struct<V>(
        self,
        _name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_map<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let depth = self.enter()?;

        // Assume object, then get_own_property_names
        let obj = v8::Local::<v8::Object>::try_from(self.input)
            .map_err(|_| Error::ExpectedObject(self.input.type_repr()))?;

        if let Ok(map) = v8::Local::<v8::Map>::try_from(self.input) {
            // `as_array` copies the whole Map: its size is compared with what
            // is left of the conversion's values before it is copied.
            let size = map.size();

            if size > self.values.remaining() {
                return Err(Error::ValueLimit(MAX_VALUES));
            }

            let pairs_array = map.as_array(self.scope);
            let map = MapPairsAccess {
                pos: 0,
                len: pairs_array.length(),
                obj: pairs_array,
                scope: self.scope,
                depth,
                values: self.values.clone(),
            };
            visitor.visit_map(map)
        } else {
            visitor.visit_map(MapObjectAccess::new(obj, self.scope, depth, &self.values)?)
        }
    }

    fn deserialize_struct<V>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        match name {
            JsBuffer::MAGIC_NAME => {
                visit_magic(visitor, JsBuffer::from_v8(self.scope, self.input)?)
            }
            DetachedBuffer::MAGIC_NAME => {
                visit_magic(visitor, DetachedBuffer::from_v8(self.scope, self.input)?)
            }
            ByteString::MAGIC_NAME => {
                visit_magic(visitor, ByteString::from_v8(self.scope, self.input)?)
            }
            U16String::MAGIC_NAME => {
                visit_magic(visitor, U16String::from_v8(self.scope, self.input)?)
            }
            StringOrBuffer::MAGIC_NAME => {
                visit_magic(visitor, StringOrBuffer::from_v8(self.scope, self.input)?)
            }
            BigInt::MAGIC_NAME => visit_magic(visitor, BigInt::from_v8(self.scope, self.input)?),
            magic::GlobalValue::MAGIC_NAME => visit_magic(
                visitor,
                magic::GlobalValue::from_v8(self.scope, self.input)?,
            ),
            magic::Value::MAGIC_NAME => {
                visit_magic(visitor, magic::Value::from_v8(self.scope, self.input)?)
            }
            AnyValue::MAGIC_NAME => {
                visit_magic(visitor, AnyValue::from_v8(self.scope, self.input)?)
            }
            _ => {
                // Regular struct
                let depth = self.enter()?;
                let obj = v8::Local::<v8::Object>::try_from(self.input)
                    .map_err(|_| Error::ExpectedObject(self.input.type_repr()))?;

                // Fields names are a hint and must be inferred when not provided
                if fields.is_empty() {
                    visitor.visit_map(MapObjectAccess::new(obj, self.scope, depth, &self.values)?)
                } else {
                    visitor.visit_map(StructAccess {
                        obj,
                        scope: self.scope,
                        keys: fields.iter(),
                        next_value: None,
                        depth,
                        values: self.values.clone(),
                    })
                }
            }
        }
    }

    /// To be compatible with `serde-json`, we expect enums to be:
    /// - `"Variant"`: strings for unit variants, i.e: Enum::Variant
    /// - `{ Variant: payload }`: single K/V pairs, converted to `Enum::Variant { payload }`
    fn deserialize_enum<V>(
        self,
        _name: &str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        let depth = self.enter()?;

        // Unit variant
        if self.input.is_string() || self.input.is_string_object() {
            let payload = v8::undefined(self.scope).into();
            visitor.visit_enum(EnumAccess {
                scope: self.scope,
                tag: self.input,
                payload,
                depth,
                values: self.values.clone(),
            })
        }
        // Struct or tuple variant
        else if let Ok(obj) = v8::Local::<v8::Object>::try_from(self.input) {
            // Unpack single-key. Every read runs the guest's own code (a Proxy
            // trap): when it throws, its exception is pending and is the
            // answer (blackbox/CONTRACT.md, "Arguments").
            let tag = {
                let prop_names = obj.get_own_property_names(self.scope, Default::default());
                let prop_names = prop_names.ok_or(Error::PendingException)?;
                let prop_names_len = prop_names.length();
                if prop_names_len != 1 {
                    return Err(Error::LengthMismatch(prop_names_len as usize, 1));
                }
                prop_names
                    .get_index(self.scope, 0)
                    .ok_or(Error::PendingException)?
            };

            let payload = obj
                .get(self.scope, tag)
                .ok_or(Error::PendingException)?;
            visitor.visit_enum(EnumAccess {
                scope: self.scope,
                tag,
                payload,
                depth,
                values: self.values.clone(),
            })
        } else {
            Err(Error::ExpectedEnum(self.input.type_repr()))
        }
    }

    // An identifier in Serde is the type that identifies a field of a struct or
    // the variant of an enum. In JSON, struct fields and enum variants are
    // represented as strings. In other formats they may be represented as
    // numeric indices.
    fn deserialize_identifier<V>(self, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V>(self, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        visitor.visit_none()
    }

    fn deserialize_bytes<V>(self, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        magic::buffer::JsBuffer::from_v8(self.scope, self.input)
            .and_then(|zb| visitor.visit_bytes(&zb))
    }

    fn deserialize_byte_buf<V>(self, visitor: V) -> Result<V::Value>
    where
        V: Visitor<'de>,
    {
        magic::buffer::JsBuffer::from_v8(self.scope, self.input)
            .and_then(|zb| visitor.visit_byte_buf(Vec::from(&*zb)))
    }
}

struct MapObjectAccess<'a, 's, 'i> {
    obj: v8::Local<'a, v8::Object>,
    keys: SeqAccess<'a, 's, 'i>,
    next_value: Option<v8::Local<'s, v8::Value>>,
    depth: u32,
    values: Values,
}

impl<'a, 's, 'i> MapObjectAccess<'a, 's, 'i> {
    pub fn new(
        obj: v8::Local<'a, v8::Object>,
        scope: &'a mut v8::PinScope<'s, 'i>,
        depth: u32,
        values: &Values,
    ) -> Result<Self> {
        values.take()?;
        // A Proxy's `ownKeys` is the guest's code: when it throws, its
        // exception is pending and is the answer.
        let keys = obj
            .get_own_property_names(
                scope,
                v8::GetPropertyNamesArgsBuilder::new()
                    .key_conversion(v8::KeyConversionMode::ConvertToString)
                    .build(),
            )
            .ok_or(Error::PendingException)?;

        // The keys are fetched (V8 has no cheaper count for an object), and
        // the fetch is bounded by the object's own size: the conversion stops
        // here, before the first value is read, when they are more than what is
        // left of it.
        if keys.length() as usize > values.remaining() {
            return Err(Error::ValueLimit(MAX_VALUES));
        }

        Ok(Self {
            obj,
            keys: SeqAccess::new(keys.into(), scope, 0..keys.length(), depth, values),
            next_value: None,
            depth,
            values: values.clone(),
        })
    }
}

impl<'de> de::MapAccess<'de> for MapObjectAccess<'_, '_, '_> {
    type Error = Error;

    fn next_key_seed<K: de::DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>> {
        while let Some(key) = self.keys.next_element::<magic::Value>()? {
            // A property read runs the guest's own code (a getter, a Proxy
            // trap); a throw is pending and is the answer.
            let v8_val = self
                .obj
                .get(self.keys.scope, key.v8_value)
                .ok_or(Error::PendingException)?;
            if v8_val.is_undefined() {
                // Historically keys/value pairs with undefined values are not added to the output
                continue;
            }
            self.next_value = Some(v8_val);
            let mut deserializer =
                Deserializer::inside(self.keys.scope, key.v8_value, self.depth, &self.values);
            return seed.deserialize(&mut deserializer).map(Some);
        }
        Ok(None)
    }

    fn next_value_seed<V: de::DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value> {
        let v8_val = self
            .next_value
            .take()
            .expect("Call next_key_seed before next_value_seed");
        let mut deserializer = Deserializer::inside(self.keys.scope, v8_val, self.depth, &self.values);
        seed.deserialize(&mut deserializer)
    }

    fn size_hint(&self) -> Option<usize> {
        self.keys.size_hint()
    }
}

struct MapPairsAccess<'a, 's, 'i> {
    obj: v8::Local<'a, v8::Array>,
    pos: u32,
    len: u32,
    scope: &'a mut v8::PinScope<'s, 'i>,
    depth: u32,
    values: Values,
}

impl<'de> de::MapAccess<'de> for MapPairsAccess<'_, '_, '_> {
    type Error = Error;

    fn next_key_seed<K: de::DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>> {
        if self.pos < self.len {
            self.values.take()?;
            // A Proxy trap on the pairs array is the guest's code: a throw is
            // pending and is the answer.
            let v8_key = self
                .obj
                .get_index(self.scope, self.pos)
                .ok_or(Error::PendingException)?;
            self.pos += 1;
            let mut deserializer = Deserializer::inside(self.scope, v8_key, self.depth, &self.values);
            let k = seed.deserialize(&mut deserializer)?;
            Ok(Some(k))
        } else {
            Ok(None)
        }
    }

    fn next_value_seed<V: de::DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value> {
        debug_assert!(self.pos < self.len);
        let v8_val = self
            .obj
            .get_index(self.scope, self.pos)
            .ok_or(Error::PendingException)?;
        self.pos += 1;
        let mut deserializer = Deserializer::inside(self.scope, v8_val, self.depth, &self.values);
        seed.deserialize(&mut deserializer)
    }

    fn size_hint(&self) -> Option<usize> {
        Some((self.len - self.pos) as usize / 2)
    }
}

struct StructAccess<'a, 's, 'i> {
    obj: v8::Local<'a, v8::Object>,
    scope: &'a mut v8::PinScope<'s, 'i>,
    keys: std::slice::Iter<'static, &'static str>,
    next_value: Option<v8::Local<'s, v8::Value>>,
    depth: u32,
    values: Values,
}

impl<'de> de::MapAccess<'de> for StructAccess<'_, '_, '_> {
    type Error = Error;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>>
    where
        K: de::DeserializeSeed<'de>,
    {
        for field in self.keys.by_ref() {
            let key = v8_struct_key(self.scope, field).into();
            // A field read runs the guest's own code: a throw is pending and is
            // the answer.
            let val = self
                .obj
                .get(self.scope, key)
                .ok_or(Error::PendingException)?;
            if val.is_undefined() {
                // Historically keys/value pairs with undefined values are not added to the output
                continue;
            }
            self.values.take()?;
            self.next_value = Some(val);
            let mut deserializer = Deserializer::inside(self.scope, key, self.depth, &self.values);
            return seed.deserialize(&mut deserializer).map(Some);
        }
        Ok(None)
    }

    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value>
    where
        V: de::DeserializeSeed<'de>,
    {
        let val = self
            .next_value
            .take()
            .expect("Call next_key_seed before next_value_seed");
        let mut deserializer = Deserializer::inside(self.scope, val, self.depth, &self.values);
        seed.deserialize(&mut deserializer)
    }
}

struct SeqAccess<'a, 's, 'i> {
    obj: v8::Local<'a, v8::Object>,
    scope: &'a mut v8::PinScope<'s, 'i>,
    range: std::ops::Range<u32>,
    depth: u32,
    values: Values,
}

impl<'a, 's, 'i> SeqAccess<'a, 's, 'i> {
    pub fn new(
        obj: v8::Local<'a, v8::Object>,
        scope: &'a mut v8::PinScope<'s, 'i>,
        range: std::ops::Range<u32>,
        depth: u32,
        values: &Values,
    ) -> Self {
        Self {
            obj,
            scope,
            range,
            depth,
            values: values.clone(),
        }
    }
}

impl<'de> de::SeqAccess<'de> for SeqAccess<'_, '_, '_> {
    type Error = Error;

    fn next_element_seed<T: de::DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>> {
        if let Some(pos) = self.range.next() {
            self.values.take()?;
            // An index read runs the guest's own code: a throw is pending and
            // is the answer.
            let val = self
                .obj
                .get_index(self.scope, pos)
                .ok_or(Error::PendingException)?;
            let mut deserializer = Deserializer::inside(self.scope, val, self.depth, &self.values);
            seed.deserialize(&mut deserializer).map(Some)
        } else {
            Ok(None)
        }
    }

    fn size_hint(&self) -> Option<usize> {
        self.range.size_hint().1
    }
}

struct EnumAccess<'b, 's, 'i> {
    tag: v8::Local<'s, v8::Value>,
    payload: v8::Local<'s, v8::Value>,
    scope: &'b mut v8::PinScope<'s, 'i>,
    depth: u32,
    values: Values,
}

impl<'de, 'b, 's, 'i> de::EnumAccess<'de> for EnumAccess<'b, 's, 'i> {
    type Error = Error;
    type Variant = VariantDeserializer<'b, 's, 'i>;

    fn variant_seed<V: de::DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant)> {
        let seed = {
            let mut dtag = Deserializer::inside(self.scope, self.tag, self.depth, &self.values);
            seed.deserialize(&mut dtag)
        };
        let dpayload = VariantDeserializer::<'b, 's, 'i> {
            scope: self.scope,
            value: self.payload,
            depth: self.depth,
            values: self.values,
        };

        Ok((seed?, dpayload))
    }
}

struct VariantDeserializer<'b, 's, 'i> {
    value: v8::Local<'s, v8::Value>,
    scope: &'b mut v8::PinScope<'s, 'i>,
    depth: u32,
    values: Values,
}

impl<'de> de::VariantAccess<'de> for VariantDeserializer<'_, '_, '_> {
    type Error = Error;

    fn unit_variant(self) -> Result<()> {
        let mut d = Deserializer::inside(self.scope, self.value, self.depth, &self.values);
        de::Deserialize::deserialize(&mut d)
    }

    fn newtype_variant_seed<T: de::DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value> {
        let mut d = Deserializer::inside(self.scope, self.value, self.depth, &self.values);
        seed.deserialize(&mut d)
    }

    fn tuple_variant<V: de::Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value> {
        let mut d = Deserializer::inside(self.scope, self.value, self.depth, &self.values);
        de::Deserializer::deserialize_tuple(&mut d, len, visitor)
    }

    fn struct_variant<V: de::Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        let mut d = Deserializer::inside(self.scope, self.value, self.depth, &self.values);
        de::Deserializer::deserialize_struct(&mut d, "", fields, visitor)
    }
}

fn bigint_to_f64(b: v8::Local<v8::BigInt>) -> f64 {
    // log2(f64::MAX) == log2(1.7976931348623157e+308) == 1024
    let mut words: [u64; 16] = [0; 16]; // 1024/64 => 16 64bit words
    let (neg, words) = b.to_words_array(&mut words);
    if b.word_count() > 16 {
        return match neg {
            true => f64::NEG_INFINITY,
            false => f64::INFINITY,
        };
    }
    let sign = if neg { -1.0 } else { 1.0 };
    let x: f64 = words
        .iter()
        .enumerate()
        .map(|(i, w)| (*w as f64) * 2.0f64.powi(64 * i as i32))
        .sum();
    sign * x
}

pub fn to_utf8(s: v8::Local<v8::String>, scope: &mut v8::PinScope) -> String {
    to_utf8_fast(s, scope).unwrap_or_else(|| to_utf8_slow(s, scope))
}

fn to_utf8_fast(s: v8::Local<v8::String>, scope: &mut v8::PinScope) -> Option<String> {
    // Over-allocate by 20% to avoid checking string twice
    let str_chars = s.length();
    let capacity = (str_chars as f64 * 1.2) as usize;
    let mut buf = Vec::with_capacity(capacity);

    let mut nchars = 0;
    let bytes_len = s.write_utf8_uninit_v2(
        scope,
        buf.spare_capacity_mut(),
        v8::WriteFlags::kReplaceInvalidUtf8,
        Some(&mut nchars),
    );

    if nchars < str_chars {
        return None;
    }

    // SAFETY: write_utf8_uninit guarantees `bytes_len` bytes are initialized & valid utf8
    unsafe {
        buf.set_len(bytes_len);
        Some(String::from_utf8_unchecked(buf))
    }
}

fn to_utf8_slow(s: v8::Local<v8::String>, scope: &mut v8::PinScope) -> String {
    let capacity = s.utf8_length(scope);
    let mut buf = Vec::with_capacity(capacity);

    s.write_utf8_uninit_v2(
        scope,
        buf.spare_capacity_mut(),
        v8::WriteFlags::kReplaceInvalidUtf8,
        None,
    );

    // SAFETY: write_utf8_uninit guarantees `bytes_len` bytes are initialized & valid utf8
    unsafe {
        buf.set_len(capacity);
        String::from_utf8_unchecked(buf)
    }
}
