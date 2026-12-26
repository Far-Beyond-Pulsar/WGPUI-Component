//! `#[derive(Replicated)]`: declare which fields of a struct replicate and how.
//!
//! ```ignore
//! #[derive(Default, Replicated)]
//! struct PointLight {
//!     #[replicate]                                  // shared, last accepted write wins
//!     color: [f32; 3],
//!     #[replicate(on_commit, min = 0.0, max = 1e6)] // held and previewed until commit
//!     intensity: f32,
//!     #[replicate(lease)]                           // one writer at a time
//!     slot: u32,
//!     #[replicate(host_only)]
//!     tier: u8,
//!     #[replicate(presence)]                        // shown to others, never stored
//!     pinned: bool,
//!     cache: u32,                                   // no attribute: local
//! }
//! ```
//!
//! Keys (bare or `key = value`): `shared`, `lease`, `host_only`, `presence`;
//! `last_write`, `text`, `set_union`, `custom(id)`; `realtime`, `on_commit`,
//! `coalesce(ms)`; `role = viewer|editor|admin`; `undo = group|none`;
//! `min = n`, `max = n`, `max_len = n`. Struct-level `#[replicate(class = "Name")]`
//! names the class (default: the type name).

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{parse_macro_input, Data, DeriveInput, Fields, LitFloat, LitInt, LitStr};

#[proc_macro_derive(Replicated, attributes(replicate))]
pub fn derive_replicated(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand(&input) {
        Ok(t) => t.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

struct FieldSpec {
    ident: syn::Ident,
    ty: syn::Type,
    policy: TokenStream2,
    range: TokenStream2,
    max_len: TokenStream2,
}

fn parse_number(input: syn::parse::ParseStream) -> syn::Result<f64> {
    let neg = input.peek(syn::Token![-]);
    if neg {
        input.parse::<syn::Token![-]>()?;
    }
    let v: f64 = if input.peek(LitFloat) {
        input.parse::<LitFloat>()?.base10_parse()?
    } else {
        input.parse::<LitInt>()?.base10_parse::<f64>()?
    };
    Ok(if neg { -v } else { v })
}

fn expand(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let name = &input.ident;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(&input.generics, "Replicated does not support generic structs"));
    }
    let fields = match &input.data {
        Data::Struct(s) => match &s.fields {
            Fields::Named(f) => &f.named,
            _ => return Err(syn::Error::new_spanned(name, "Replicated needs a struct with named fields")),
        },
        _ => return Err(syn::Error::new_spanned(name, "Replicated needs a struct")),
    };

    let mut class_name = name.to_string();
    for a in &input.attrs {
        if a.path().is_ident("replicate") {
            a.parse_nested_meta(|m| {
                if m.path.is_ident("class") {
                    class_name = m.value()?.parse::<LitStr>()?.value();
                    Ok(())
                } else {
                    Err(m.error("unknown struct-level key (expected `class`)"))
                }
            })?;
        }
    }

    let mut specs: Vec<FieldSpec> = Vec::new();
    for f in fields {
        let attr = match f.attrs.iter().find(|a| a.path().is_ident("replicate")) {
            Some(a) => a,
            None => continue, // local
        };
        let mut mode = quote!(::collab::Mode::Shared);
        let mut merge = quote!(::collab::Merge::LastWrite);
        let mut rate = quote!(::collab::Rate::Realtime);
        let mut role = quote!(::collab::Role::Editor);
        let mut undo = quote!(::collab::UndoPolicy::Group);
        let (mut min, mut max): (Option<f64>, Option<f64>) = (None, None);
        let mut max_len = quote!(::collab::schema::DEFAULT_MAX_LEN);

        if !matches!(attr.meta, syn::Meta::Path(_)) {
            attr.parse_nested_meta(|m| {
                let p = &m.path;
                if p.is_ident("shared") {
                    mode = quote!(::collab::Mode::Shared);
                } else if p.is_ident("lease") {
                    mode = quote!(::collab::Mode::Lease);
                } else if p.is_ident("host_only") {
                    mode = quote!(::collab::Mode::HostOnly);
                } else if p.is_ident("presence") {
                    mode = quote!(::collab::Mode::PresenceOnly);
                } else if p.is_ident("last_write") {
                    merge = quote!(::collab::Merge::LastWrite);
                } else if p.is_ident("text") {
                    merge = quote!(::collab::Merge::Text);
                } else if p.is_ident("set_union") {
                    merge = quote!(::collab::Merge::SetUnion);
                } else if p.is_ident("custom") {
                    let c;
                    syn::parenthesized!(c in m.input);
                    let id: LitInt = c.parse()?;
                    merge = quote!(::collab::Merge::Custom(#id));
                } else if p.is_ident("realtime") {
                    rate = quote!(::collab::Rate::Realtime);
                } else if p.is_ident("on_commit") {
                    rate = quote!(::collab::Rate::OnCommit);
                } else if p.is_ident("coalesce") {
                    let c;
                    syn::parenthesized!(c in m.input);
                    let ms: LitInt = c.parse()?;
                    rate = quote!(::collab::Rate::Coalesce(#ms));
                } else if p.is_ident("role") {
                    let v: syn::Ident = m.value()?.parse()?;
                    role = match v.to_string().as_str() {
                        "viewer" => quote!(::collab::Role::Viewer),
                        "editor" => quote!(::collab::Role::Editor),
                        "admin" => quote!(::collab::Role::Admin),
                        _ => return Err(m.error("role must be viewer, editor or admin")),
                    };
                } else if p.is_ident("undo") {
                    let v: syn::Ident = m.value()?.parse()?;
                    undo = match v.to_string().as_str() {
                        "group" => quote!(::collab::UndoPolicy::Group),
                        "none" => quote!(::collab::UndoPolicy::None),
                        _ => return Err(m.error("undo must be group or none")),
                    };
                } else if p.is_ident("min") {
                    min = Some(m.value()?.call(parse_number)?);
                } else if p.is_ident("max") {
                    max = Some(m.value()?.call(parse_number)?);
                } else if p.is_ident("max_len") {
                    let n: LitInt = m.value()?.parse()?;
                    max_len = quote!(#n);
                } else {
                    return Err(m.error("unknown replicate key"));
                }
                Ok(())
            })?;
        }
        let range = match (min, max) {
            (None, None) => quote!(::core::option::Option::None),
            (lo, hi) => {
                let lo = lo.unwrap_or(f64::NEG_INFINITY);
                let hi = hi.unwrap_or(f64::INFINITY);
                let lo = if lo.is_infinite() { quote!(f64::NEG_INFINITY) } else { quote!(#lo) };
                let hi = if hi.is_infinite() { quote!(f64::INFINITY) } else { quote!(#hi) };
                quote!(::core::option::Option::Some((#lo, #hi)))
            }
        };
        let policy = quote!(
            ::collab::Policy::SHARED
                .mode(#mode)
                .merge(#merge)
                .rate(#rate)
                .role(#role)
                .undo(#undo)
        );
        specs.push(FieldSpec {
            ident: f.ident.clone().expect("named"),
            ty: f.ty.clone(),
            policy,
            range,
            max_len,
        });
    }

    let n = specs.len();
    let descs = specs.iter().map(|s| {
        let fname = s.ident.to_string();
        let ty = &s.ty;
        let (policy, range, max_len) = (&s.policy, &s.range, &s.max_len);
        quote!(::collab::FieldDesc {
            name: #fname,
            kind: <#ty as ::collab::Field>::KIND,
            policy: #policy,
            range: #range,
            max_len: #max_len,
            fixed_len: <#ty as ::collab::Field>::FIXED_LEN,
        })
    });
    let get_arms = specs.iter().enumerate().map(|(i, s)| {
        let id = &s.ident;
        quote!(#i => ::core::option::Option::Some(::collab::Field::to_value(&self.#id)))
    });
    let set_arms = specs.iter().enumerate().map(|(i, s)| {
        let id = &s.ident;
        let ty = &s.ty;
        quote!(#i => {
            <Self as ::collab::Replicated>::schema().fields[#i].check(value)?;
            self.#id = <#ty as ::collab::Field>::from_value(value)?;
            ::core::result::Result::Ok(())
        })
    });

    Ok(quote! {
        impl ::collab::Replicated for #name {
            fn schema() -> &'static ::collab::ClassSchema {
                static FIELDS: [::collab::FieldDesc; #n] = [ #(#descs),* ];
                fn defaults() -> ::std::vec::Vec<::collab::Value> {
                    <#name as ::collab::Replicated>::to_values(&<#name as ::core::default::Default>::default())
                }
                static SCHEMA: ::collab::ClassSchema = ::collab::ClassSchema { name: #class_name, fields: &FIELDS, defaults };
                &SCHEMA
            }
            fn get(&self, index: usize) -> ::core::option::Option<::collab::Value> {
                match index { #(#get_arms,)* _ => ::core::option::Option::None }
            }
            fn set(&mut self, index: usize, value: &::collab::Value) -> ::core::result::Result<(), ::collab::FieldError> {
                match index { #(#set_arms,)* _ => ::core::result::Result::Err(::collab::FieldError::Index) }
            }
        }
    })
}
