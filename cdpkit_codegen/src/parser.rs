use serde::{de, Deserialize, Deserializer};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Protocol {
    pub version: Version,
    pub domains: Vec<Domain>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Version {
    pub major: String,
    pub minor: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Domain {
    pub domain: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub experimental: bool,
    #[serde(default)]
    pub deprecated: bool,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub types: Vec<TypeDef>,
    #[serde(default)]
    pub commands: Vec<Command>,
    #[serde(default)]
    pub events: Vec<Event>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TypeDef {
    pub id: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub experimental: bool,
    #[serde(default)]
    pub deprecated: bool,
    #[serde(rename = "type")]
    pub type_: Option<String>,
    #[serde(default)]
    pub properties: Vec<Property>,
    #[serde(default)]
    #[serde(rename = "enum")]
    pub enum_: Vec<String>,
    #[serde(default)]
    pub items: Option<Box<TypeRef>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Command {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub redirect: Option<String>,
    #[serde(default)]
    pub experimental: bool,
    #[serde(default)]
    pub deprecated: bool,
    #[serde(default)]
    pub parameters: Vec<Property>,
    #[serde(default)]
    pub returns: Vec<Property>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub experimental: bool,
    #[serde(default)]
    pub deprecated: bool,
    #[serde(default)]
    pub parameters: Vec<Property>,
}

#[derive(Debug, Clone)]
pub(crate) struct Property {
    pub name: String,
    pub description: Option<String>,
    pub optional: bool,
    pub experimental: bool,
    pub deprecated: bool,
    pub type_ref: TypeRef,
}

#[derive(Debug, Clone)]
pub(crate) enum TypeRef {
    Simple {
        type_: String,
        items: Option<Box<TypeRef>>,
        enum_: Vec<String>,
    },
    Ref {
        ref_: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProperty {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    experimental: bool,
    #[serde(default)]
    deprecated: bool,
    #[serde(default, rename = "type")]
    type_: Option<String>,
    #[serde(default, rename = "$ref")]
    ref_: Option<String>,
    #[serde(default)]
    items: Option<Box<TypeRef>>,
    #[serde(default, rename = "enum")]
    enum_: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTypeRef {
    #[serde(default, rename = "type")]
    type_: Option<String>,
    #[serde(default, rename = "$ref")]
    ref_: Option<String>,
    #[serde(default)]
    items: Option<Box<TypeRef>>,
    #[serde(default, rename = "enum")]
    enum_: Option<Vec<String>>,
}

impl<'de> Deserialize<'de> for Property {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawProperty::deserialize(deserializer)?;
        let type_ref = decode_type_ref(raw.type_, raw.ref_, raw.items, raw.enum_)?;
        Ok(Self {
            name: raw.name,
            description: raw.description,
            optional: raw.optional,
            experimental: raw.experimental,
            deprecated: raw.deprecated,
            type_ref,
        })
    }
}

impl<'de> Deserialize<'de> for TypeRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawTypeRef::deserialize(deserializer)?;
        decode_type_ref(raw.type_, raw.ref_, raw.items, raw.enum_)
    }
}

fn decode_type_ref<E>(
    type_: Option<String>,
    ref_: Option<String>,
    items: Option<Box<TypeRef>>,
    enum_: Option<Vec<String>>,
) -> Result<TypeRef, E>
where
    E: de::Error,
{
    match (type_, ref_) {
        (Some(type_), None) => Ok(TypeRef::Simple {
            type_,
            items,
            enum_: enum_.unwrap_or_default(),
        }),
        (None, Some(ref_)) if items.is_none() && enum_.is_none() => Ok(TypeRef::Ref { ref_ }),
        (Some(_), Some(_)) => Err(E::custom("schema cannot contain both `type` and `$ref`")),
        (None, Some(_)) => Err(E::custom("`$ref` schema cannot contain `items` or `enum`")),
        (None, None) => Err(E::custom(
            "schema must contain exactly one of `type` or `$ref`",
        )),
    }
}
