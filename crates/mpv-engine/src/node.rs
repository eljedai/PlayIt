//! Conversion between libmpv's `mpv_node` trees and `serde_json::Value`.
//!
//! mpv exposes structured data (like `track-list` or `video-params`) through
//! the node API. Converting to JSON once and working with `serde_json` keeps
//! the rest of the codebase free of unsafe pointer walks.

use serde_json::{Map, Value};

use crate::sys::{mpv_format, mpv_node, mpv_node_list, mpv_free_node_contents};

impl mpv_node {
    /// Recursively converts a node tree into a JSON value.
    ///
    /// # Safety
    ///
    /// `node` must be a valid node obtained from libmpv. The node itself is
    /// *not* freed; call [`mpv_free_node_contents`] when done with it.
    pub unsafe fn to_json(&self) -> Value {
        match self.format {
            mpv_format::MPV_FORMAT_NONE => Value::Null,
            mpv_format::MPV_FORMAT_STRING => {
                let ptr = self.u.string;
                if ptr.is_null() {
                    Value::Null
                } else {
                    Value::String(
                        std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned(),
                    )
                }
            }
            mpv_format::MPV_FORMAT_FLAG => Value::Bool(self.u.flag != 0),
            mpv_format::MPV_FORMAT_INT64 => Value::from(self.u.int64),
            mpv_format::MPV_FORMAT_DOUBLE => {
                let d = self.u.double_;
                // JSON has no NaN/Inf; map them to null so downstream code
                // doesn't have to think about it.
                if d.is_finite() {
                    Value::from(d)
                } else {
                    Value::Null
                }
            }
            mpv_format::MPV_FORMAT_NODE_ARRAY | mpv_format::MPV_FORMAT_NODE_MAP => {
                let list: *mut mpv_node_list = self.u.list;
                if list.is_null() {
                    return Value::Array(vec![]);
                }
                unsafe { node_list_to_json(list) }
            }
            mpv_format::MPV_FORMAT_BYTE_ARRAY => {
                let ba = self.u.ba;
                if ba.is_null() || (*ba).data.is_null() {
                    Value::Array(vec![])
                } else {
                    let size = (*ba).size;
                    let bytes = std::slice::from_raw_parts((*ba).data as *const u8, size);
                    Value::Array(bytes.iter().map(|b| Value::from(*b as u64)).collect())
                }
            }
            _ => Value::Null,
        }
    }
}

unsafe fn node_list_to_json(list: *mut mpv_node_list) -> Value {
    let num = (*list).num;
    if num <= 0 {
        return if (*list).keys.is_null() {
            Value::Array(vec![])
        } else {
            Value::Object(Map::new())
        };
    }
    let values = (*list).values;
    if values.is_null() {
        return Value::Array(vec![]);
    }
    let items = std::slice::from_raw_parts(values, num as usize);

    if (*list).keys.is_null() {
        // Array
        Value::Array(items.iter().map(|n| unsafe { n.to_json() }).collect())
    } else {
        // Map
        let keys = std::slice::from_raw_parts((*list).keys, num as usize);
        let mut map = Map::new();
        for (i, node) in items.iter().enumerate() {
            let key_ptr = keys[i];
            if key_ptr.is_null() {
                continue;
            }
            let key = std::ffi::CStr::from_ptr(key_ptr).to_string_lossy().into_owned();
            map.insert(key, unsafe { node.to_json() });
        }
        Value::Object(map)
    }
}

/// Frees any memory allocated inside a node tree.
///
/// # Safety
///
/// `node` must have been produced by libmpv and not freed yet.
pub unsafe fn free_node(node: &mut mpv_node) {
    mpv_free_node_contents(node);
    node.format = mpv_format::MPV_FORMAT_NONE;
    node.u = unsafe { std::mem::zeroed() };
}

/// Queries a property as a node and converts it to JSON.
///
/// # Safety
///
/// `ctx` must be a valid mpv handle, accessed with proper serialization.
pub unsafe fn get_property_json(ctx: *mut crate::sys::mpv_handle, name: &str) -> Option<Value> {
    let cname = crate::sys::to_c_str(name);
    let mut node = unsafe { std::mem::zeroed::<mpv_node>() };
    let ret = unsafe {
        crate::sys::mpv_get_property(
            ctx,
            cname.as_ptr(),
            mpv_format::MPV_FORMAT_NODE,
            &mut node as *mut mpv_node as *mut libc::c_void,
        )
    };
    if ret < 0 {
        log::debug!("property {name:?} unavailable: {}", crate::sys::error_string(ret));
        return None;
    }
    let json = unsafe { node.to_json() };
    unsafe { free_node(&mut node) };
    Some(json)
}