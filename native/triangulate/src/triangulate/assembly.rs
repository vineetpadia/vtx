//! Product names for placed bodies, from the assembly structure of a STEP file.
use super::*;
use std::sync::Arc;
use step::ap214::{
    ContextDependentShapeRepresentation_, NextAssemblyUsageOccurrence_, ProductDefinitionFormationWithSpecifiedSource_,
    ProductDefinitionFormation_, ProductDefinitionShape_, ProductDefinition_, Product_,
};
use step::step_file::decode_label;

/// One occurrence of a component in the walk over the assembly.
pub(super) struct Node {
    /// Slash-separated ancestors and own product. Empty at the root.
    path: Arc<str>,
    solids: usize,
    /// Other components are placed inside it.
    contains: bool,
}

pub(super) struct Occurrences {
    /// Component name for each transformed relationship, by entity.
    names: HashMap<usize, String>,
    pub nodes: Vec<Node>,
}

fn segment(name: &str) -> String {
    // A slash separates levels, so show one inside a name as a lookalike.
    decode_label(name).trim().replace('/', "∕")
}

fn product_name(s: &StepFile, usage: &NextAssemblyUsageOccurrence_) -> Option<String> {
    let definition: &ProductDefinition_ = s.entity(usage.related_product_definition)?;
    let product = match s.entity::<ProductDefinitionFormation_>(definition.formation) {
        Some(formation) => formation.of_product,
        None => s.entity::<ProductDefinitionFormationWithSpecifiedSource_>(definition.formation.cast())?.of_product,
    };
    let product: &Product_ = s.entity(product)?;
    [product.name.0, product.id.0].iter().map(|n| segment(n)).find(|n| !n.is_empty())
}

impl Occurrences {
    pub fn new(s: &StepFile) -> Self {
        let mut names = HashMap::new();
        for e in &s.0 {
            let Some(shape) = ContextDependentShapeRepresentation_::try_from_entity(e) else { continue };
            let name = s.entity::<ProductDefinitionShape_>(shape.represented_product_relation)
                .and_then(|d| s.entity::<NextAssemblyUsageOccurrence_>(d.definition.cast()))
                .and_then(|usage| product_name(s, usage)
                    .or_else(|| Some(segment(usage.name.0)).filter(|n| !n.is_empty())));
            if let Some(name) = name {
                names.insert(shape.representation_relation.0, name);
            }
        }
        Self { names, nodes: vec![Node { path: "".into(), solids: 0, contains: false }] }
    }

    /// Enter the children of `parent`. Repeated components under one parent
    /// are numbered while they have children of their own, to stay apart.
    pub fn enter(&mut self, parent: usize, relationships: impl Iterator<Item = (usize, bool)> + Clone) -> Vec<usize> {
        let mut total: HashMap<&str, usize> = HashMap::new();
        for (id, _) in relationships.clone() {
            if let Some(name) = self.names.get(&id) {
                *total.entry(name).or_default() += 1;
            }
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        let mut result = Vec::new();
        let mut nodes = Vec::new();
        for (id, assembly) in relationships {
            // An unnamed level adds nothing: keep the parent's path.
            let mut path = self.nodes[parent].path.to_string();
            if let Some(name) = self.names.get(&id) {
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(name);
                let number = seen.entry(name).or_default();
                *number += 1;
                if assembly && total[name.as_str()] > 1 {
                    path.push_str(&format!(" ({number})"));
                }
            }
            result.push(self.nodes.len() + nodes.len());
            nodes.push(Node { path: path.into(), solids: 0, contains: false });
        }
        self.nodes[parent].contains |= !nodes.is_empty();
        self.nodes.extend(nodes);
        result
    }

    pub fn add_solid(&mut self, node: usize) {
        self.nodes[node].solids += 1;
    }

    /// The product path, telling apart the bodies of a multi-body product.
    pub fn label(&self, node: usize, body: &str) -> String {
        let Node { path, solids, contains } = &self.nodes[node];
        let body = segment(body);
        if path.is_empty() {
            body
        } else {
            // A product with its own solid and further components is a folder:
            // list the solid inside it, not as a second row of the same name.
            let mut label = path.to_string();
            if *contains {
                label.push('/');
                label.push_str(path.rsplit('/').next().unwrap_or(path));
            }
            if *solids > 1 && !body.is_empty() {
                label.push_str(" · ");
                label.push_str(&body);
            }
            label
        }
    }
}
