//! A TorchScript module over libtorch (`tch`), fed and read as `lucene-ml` documents: an
//! input named `<group>.<key>` goes into a dict argument with its group's other arrays at the
//! position of the group's first array, any other input is a positional argument; an output
//! is a tensor, a list or tuple of them, or a dict whose keys name its tensors.

use tch::{CModule, IValue, Kind, Tensor};

use crate::proto::{self, Data, Out};
use crate::serve::Module;

/// A loaded TorchScript module.
pub struct Torch(CModule);

/// Loads the TorchScript file at `path`.
///
/// # Errors
/// The file is not a TorchScript module libtorch can read.
pub fn load(path: &str) -> Result<Torch, String> {
    CModule::load(path)
        .map(Torch)
        .map_err(|e| format!("cannot load the model: {e}"))
}

/// One forward argument before the dict members are gathered.
enum Arg {
    Positional(Tensor),
    Dict(Vec<(String, Tensor)>),
}

/// Groups the inputs into arguments.
fn arguments(inputs: &[(String, Vec<i64>)]) -> Vec<IValue> {
    let mut args: Vec<(Option<String>, Arg)> = Vec::new();
    for (name, values) in inputs {
        let tensor = Tensor::from_slice(values).unsqueeze(0);
        match name.split_once('.') {
            None => args.push((None, Arg::Positional(tensor))),
            Some((group, key)) => {
                let slot = args.iter_mut().find(|(g, _)| g.as_deref() == Some(group));
                match slot {
                    Some((_, Arg::Dict(members))) => members.push((key.to_owned(), tensor)),
                    _ => args.push((
                        Some(group.to_owned()),
                        Arg::Dict(vec![(key.to_owned(), tensor)]),
                    )),
                }
            }
        }
    }
    args.into_iter()
        .map(|(_, arg)| match arg {
            Arg::Positional(t) => IValue::Tensor(t),
            Arg::Dict(members) => IValue::GenericDict(
                members
                    .into_iter()
                    .map(|(k, t)| (IValue::String(k), IValue::Tensor(t)))
                    .collect(),
            ),
        })
        .collect()
}

/// A tensor's values in the type the protocol carries: floats as float32, anything else as int64.
fn data_of(tensor: &Tensor) -> Result<Data, String> {
    let flat = tensor.flatten(0, -1);
    match flat.kind() {
        Kind::Float | Kind::Double | Kind::Half | Kind::BFloat16 => {
            Vec::<f32>::try_from(&flat.to_kind(Kind::Float))
                .map(Data::F32)
                .map_err(|e| format!("cannot read an output: {e}"))
        }
        _ => Vec::<i64>::try_from(&flat.to_kind(Kind::Int64))
            .map(Data::I64)
            .map_err(|e| format!("cannot read an output: {e}")),
    }
}

fn out_of(name: String, group: u32, tensor: &Tensor) -> Result<Out, String> {
    let shape = tensor
        .size()
        .into_iter()
        .map(|d| u32::try_from(d).map_err(|_| "an output dimension is out of range".to_owned()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Out {
        name,
        group,
        shape,
        data: data_of(tensor)?,
    })
}

/// Adds an output, refusing the one past the protocol's bound.
fn push(outs: &mut Vec<Out>, out: Out) -> Result<(), String> {
    if outs.len() >= proto::MAX_TENSORS {
        return Err("the model returned too many tensors".into());
    }
    outs.push(out);
    Ok(())
}

/// Flattens an output value into `outs`; `group` is the dict's number, 0 outside a dict.
fn flatten(
    value: &IValue,
    name: &str,
    group: u32,
    next_group: &mut u32,
    outs: &mut Vec<Out>,
) -> Result<(), String> {
    match value {
        IValue::Tensor(t) => push(outs, out_of(name.to_owned(), group, t)?)?,
        IValue::Tuple(items) | IValue::GenericList(items) => {
            for item in items {
                flatten(item, name, group, next_group, outs)?;
            }
        }
        IValue::TensorList(items) => {
            for t in items {
                push(outs, out_of(name.to_owned(), group, t)?)?;
            }
        }
        IValue::GenericDict(pairs) => {
            // ARITH: a model returns at most MAX_TENSORS values, so a dict count stays small.
            #[allow(clippy::arithmetic_side_effects)]
            {
                *next_group += 1;
            }
            let this = *next_group;
            for (key, item) in pairs {
                let key = match key {
                    IValue::String(k) => k.as_str(),
                    _ => "",
                };
                flatten(item, key, this, next_group, outs)?;
            }
        }
        _ => return Err("the model returned a value that is not a tensor".into()),
    }
    Ok(())
}

impl Module for Torch {
    fn forward(&self, inputs: &[(String, Vec<i64>)]) -> Result<Vec<Out>, String> {
        let result = self
            .0
            .forward_is(&arguments(inputs))
            .map_err(|e| format!("forward failed: {e}"))?;
        let mut outs = Vec::new();
        let mut next_group = 0;
        flatten(&result, "", 0, &mut next_group, &mut outs)?;
        Ok(outs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str, values: &[i64]) -> (String, Vec<i64>) {
        (name.to_owned(), values.to_vec())
    }

    #[test]
    fn inputs_named_for_a_group_become_one_dict_at_the_first_member_and_others_stay_positional() {
        let args = arguments(&[
            named("ids", &[1, 2]),
            named("g.input_ids", &[3, 4]),
            named("mask", &[1, 1]),
            named("g.attention_mask", &[1, 1]),
        ]);
        assert_eq!(args.len(), 3);
        assert!(matches!(&args[0], IValue::Tensor(_)));
        match &args[1] {
            IValue::GenericDict(pairs) => {
                let keys: Vec<_> = pairs
                    .iter()
                    .map(|(k, _)| match k {
                        IValue::String(s) => s.clone(),
                        _ => String::new(),
                    })
                    .collect();
                assert_eq!(keys, ["input_ids", "attention_mask"]);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(&args[2], IValue::Tensor(_)));
    }

    #[test]
    fn tensors_tuples_lists_and_dicts_flatten_in_order_with_their_dict_numbered() {
        let t = |v: &[i64]| Tensor::from_slice(v);
        let value = IValue::Tuple(vec![
            IValue::Tensor(t(&[1, 2])),
            IValue::GenericDict(vec![
                (
                    IValue::String("a".into()),
                    IValue::Tensor(Tensor::from_slice(&[0.5f32])),
                ),
                (IValue::String("b".into()), IValue::Tensor(t(&[9]))),
            ]),
            IValue::GenericList(vec![IValue::Tensor(t(&[7]))]),
        ]);
        let mut outs = Vec::new();
        let mut groups = 0;
        flatten(&value, "", 0, &mut groups, &mut outs).unwrap();
        let shape: Vec<_> = outs.iter().map(|o| (o.name.as_str(), o.group)).collect();
        assert_eq!(shape, [("", 0), ("a", 1), ("b", 1), ("", 0)]);
        assert_eq!(outs[0].data, Data::I64(vec![1, 2]));
        assert_eq!(outs[1].data, Data::F32(vec![0.5]));
        assert_eq!(outs[0].shape, [2]);
    }

    #[test]
    fn a_value_that_is_not_a_tensor_and_a_seventeenth_tensor_are_refused() {
        let mut outs = Vec::new();
        assert!(flatten(&IValue::Int(3), "", 0, &mut 0, &mut outs).is_err());
        let list = |n: i64| IValue::TensorList((0..n).map(|i| Tensor::from_slice(&[i])).collect());
        let mut outs = Vec::new();
        assert!(flatten(&list(16), "", 0, &mut 0, &mut outs).is_ok());
        assert_eq!(outs.len(), 16);
        let mut outs = Vec::new();
        assert_eq!(
            flatten(&list(17), "", 0, &mut 0, &mut outs),
            Err("the model returned too many tensors".to_owned())
        );
    }
}
