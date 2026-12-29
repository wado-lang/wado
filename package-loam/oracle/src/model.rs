//! The small ONNX models the oracles write, one per case.

use prost::Message;

use crate::onnx::tensor_shape_proto::{Dimension, dimension};
use crate::onnx::type_proto::{self, Sequence, Tensor};
use crate::onnx::{
    AttributeProto, GraphProto, ModelProto, NodeProto, OperatorSetIdProto, SparseTensorProto,
    TensorProto, TensorShapeProto, TypeProto, ValueInfoProto,
};

pub const FLOAT: i32 = 1;
pub const STRING: i32 = 8;
pub const UINT8: i32 = 2;
pub const INT8: i32 = 3;
pub const UINT16: i32 = 4;
pub const INT16: i32 = 5;
pub const INT32: i32 = 6;
pub const INT64: i32 = 7;
pub const BOOL: i32 = 9;
pub const FLOAT16: i32 = 10;
pub const UINT32: i32 = 12;
pub const BFLOAT16: i32 = 16;
pub const FLOAT8E4M3FN: i32 = 17;

/// An attribute's value, by the field `AttributeProto` holds it in. A float is
/// held as written, and rounded to the f32 the model stores where it is encoded,
/// so a definition computed from the attribute reads the value as written.
#[derive(Clone)]
pub enum Attr {
    Int(i64),
    Float(f64),
    Str(String),
    Ints(Vec<i64>),
    Floats(Vec<f64>),
    Strs(Vec<String>),
    Tensor(Box<TensorProto>),
    Graph(Box<GraphProto>),
    Type(Box<TypeProto>),
}

/// A node: an operator outside the default domain is named with its domain, as
/// `com.microsoft.GroupQueryAttention`.
#[derive(Clone)]
pub struct Node {
    pub op: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub attrs: Vec<(String, Attr)>,
}

impl Node {
    #[must_use]
    pub fn attr(&self, name: &str) -> Option<&Attr> {
        self.attrs.iter().find(|(n, _)| n == name).map(|(_, a)| a)
    }
}

pub fn node(op: &str, inputs: &[&str], outputs: &[&str], attrs: &[(&str, Attr)]) -> Node {
    Node {
        op: op.to_string(),
        inputs: inputs.iter().map(ToString::to_string).collect(),
        outputs: outputs.iter().map(ToString::to_string).collect(),
        attrs: attrs
            .iter()
            .map(|(name, value)| ((*name).to_string(), value.clone()))
            .collect(),
    }
}

#[must_use]
pub fn tensor_proto(name: &str, data_type: i32, dims: &[i64], raw: Vec<u8>) -> TensorProto {
    TensorProto {
        dims: dims.to_vec(),
        data_type: Some(data_type),
        name: Some(name.to_string()),
        raw_data: Some(raw),
        ..TensorProto::default()
    }
}

/// A tensor attribute of `data_type` over `raw`, its elements' little-endian bytes.
#[must_use]
pub fn tensor_attr(name: &str, data_type: i32, dims: &[i64], raw: Vec<u8>) -> Attr {
    Attr::Tensor(Box::new(tensor_proto(name, data_type, dims, raw)))
}

/// A tensor attribute of strings.
#[must_use]
pub fn text_tensor(name: &str, dims: &[i64], texts: &[&str]) -> Attr {
    Attr::Tensor(Box::new(TensorProto {
        dims: dims.to_vec(),
        data_type: Some(STRING),
        name: Some(name.to_string()),
        string_data: texts.iter().map(|t| t.as_bytes().to_vec()).collect(),
        ..TensorProto::default()
    }))
}

/// A float tensor attribute.
#[must_use]
pub fn f32_tensor(name: &str, dims: &[i64], values: &[f32]) -> Attr {
    tensor_attr(
        name,
        FLOAT,
        dims,
        values.iter().flat_map(|v| v.to_le_bytes()).collect(),
    )
}

/// An extent of a graph input: a number, or a name the run binds.
#[derive(Clone)]
pub enum Dim {
    Value(i64),
    Param(&'static str),
}

/// The type of a tensor of `elem_type`, and its shape where `dims` states one.
#[must_use]
pub fn tensor_type(elem_type: i32, dims: Option<&[Dim]>) -> TypeProto {
    let shape = dims.map(|dims| TensorShapeProto {
        dim: dims
            .iter()
            .map(|d| Dimension {
                value: Some(match d {
                    Dim::Value(v) => dimension::Value::DimValue(*v),
                    Dim::Param(p) => dimension::Value::DimParam((*p).to_string()),
                }),
                ..Dimension::default()
            })
            .collect(),
    });
    TypeProto {
        value: Some(type_proto::Value::TensorType(Tensor {
            elem_type: Some(elem_type),
            shape,
        })),
        ..TypeProto::default()
    }
}

/// The type of a sequence of values of type `held`.
#[must_use]
pub fn sequence_type(held: TypeProto) -> TypeProto {
    TypeProto {
        value: Some(type_proto::Value::SequenceType(Box::new(Sequence {
            elem_type: Some(Box::new(held)),
        }))),
        ..TypeProto::default()
    }
}

/// A tensor's name and type, as `tensor_type` gives it.
#[must_use]
pub fn value_info(name: &str, elem_type: i32, dims: Option<&[Dim]>) -> ValueInfoProto {
    ValueInfoProto {
        name: Some(name.to_string()),
        r#type: Some(tensor_type(elem_type, dims)),
        ..ValueInfoProto::default()
    }
}

fn attribute(name: &str, value: &Attr) -> AttributeProto {
    let mut a = AttributeProto {
        name: Some(name.to_string()),
        ..AttributeProto::default()
    };
    // AttributeType's FLOAT = 1, INT = 2, STRING = 3, TENSOR = 4, GRAPH = 5, FLOATS = 6,
    // INTS = 7, STRINGS = 8.
    let kind = match value {
        Attr::Float(f) => {
            #[allow(clippy::cast_possible_truncation)]
            let f = *f as f32;
            a.f = Some(f);
            1
        }
        Attr::Int(i) => {
            a.i = Some(*i);
            2
        }
        Attr::Str(s) => {
            a.s = Some(s.as_bytes().to_vec());
            3
        }
        Attr::Tensor(t) => {
            a.t = Some(t.as_ref().clone());
            4
        }
        Attr::Graph(g) => {
            a.g = Some(g.as_ref().clone());
            5
        }
        Attr::Floats(f) => {
            #[allow(clippy::cast_possible_truncation)]
            a.floats.extend(f.iter().map(|&v| v as f32));
            6
        }
        Attr::Ints(i) => {
            a.ints.clone_from(i);
            7
        }
        Attr::Strs(s) => {
            a.strings.extend(s.iter().map(|s| s.as_bytes().to_vec()));
            8
        }
        Attr::Type(t) => {
            a.tp = Some(t.as_ref().clone());
            13
        }
    };
    a.r#type = Some(kind);
    a
}

#[must_use]
pub fn node_proto(n: &Node) -> NodeProto {
    let (domain, op) = match n.op.rsplit_once('.') {
        Some((domain, op)) => (Some(domain.to_string()), op),
        None => (None, n.op.as_str()),
    };
    NodeProto {
        input: n.inputs.clone(),
        output: n.outputs.clone(),
        op_type: Some(op.to_string()),
        domain,
        attribute: n
            .attrs
            .iter()
            .map(|(name, value)| attribute(name, value))
            .collect(),
        ..NodeProto::default()
    }
}

/// A graph's parts, each list in the order the model holds it.
pub struct Graph<'a> {
    pub name: &'a str,
    pub nodes: &'a [Node],
    pub initializers: Vec<TensorProto>,
    pub inputs: Vec<ValueInfoProto>,
    pub outputs: Vec<ValueInfoProto>,
}

#[must_use]
pub fn graph_proto(graph: Graph) -> GraphProto {
    GraphProto {
        node: graph.nodes.iter().map(node_proto).collect(),
        name: Some(graph.name.to_string()),
        initializer: graph.initializers,
        input: graph.inputs,
        output: graph.outputs,
        ..GraphProto::default()
    }
}

/// The model `bytes` with its initializer `name` held as a sparse tensor, which
/// lists each element but 0 by its index along each axis.
///
/// # Panics
///
/// Where `bytes` hold no model of such an initializer.
#[must_use]
pub fn held_sparse(bytes: &[u8], name: &str) -> Vec<u8> {
    let mut model = ModelProto::decode(bytes).expect("a model");
    let graph = model.graph.as_mut().expect("a graph");
    let at = graph
        .initializer
        .iter()
        .position(|t| t.name.as_deref() == Some(name))
        .expect("the initializer");
    let whole = graph.initializer.remove(at);
    let raw = whole.raw_data.expect("raw data");
    let count: i64 = whole.dims.iter().product();
    let width = raw.len() / usize::try_from(count).expect("a count");
    let (mut listed, mut indices) = (Vec::new(), Vec::new());
    let mut nonzero = 0;
    for (place, element) in (0..count).zip(raw.chunks(width)) {
        if element.iter().all(|b| *b == 0) {
            continue;
        }
        nonzero += 1;
        listed.extend_from_slice(element);
        let mut below = count;
        for extent in &whole.dims {
            below /= extent;
            indices.extend((place / below % extent).to_le_bytes());
        }
    }
    let rank = i64::try_from(whole.dims.len()).expect("a rank");
    let element = whole.data_type.expect("an element type");
    graph.sparse_initializer.push(SparseTensorProto {
        values: Some(tensor_proto(name, element, &[nonzero], listed)),
        indices: Some(tensor_proto("", INT64, &[nonzero, rank], indices)),
        dims: whole.dims,
    });
    model.encode_to_vec()
}

/// The model of IR version 8 over `graph`, importing `opset` of the default
/// domain and each of `domains` at its version.
#[must_use]
pub fn model_proto(graph: Graph, opset: i64, domains: &[(&str, i64)]) -> Vec<u8> {
    let mut opset_import = vec![OperatorSetIdProto {
        domain: None,
        version: Some(opset),
    }];
    opset_import.extend(domains.iter().map(|(domain, version)| OperatorSetIdProto {
        domain: Some((*domain).to_string()),
        version: Some(*version),
    }));
    ModelProto {
        ir_version: Some(8),
        opset_import,
        graph: Some(graph_proto(graph)),
        ..ModelProto::default()
    }
    .encode_to_vec()
}
