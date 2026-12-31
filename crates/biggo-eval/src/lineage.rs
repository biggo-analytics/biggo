//! The logical data flow. Keep SQL, expression literals and server addresses out of the report.
use biggo_plan::{Format, Plan, source};
use serde_json::{Value, json};

pub fn report(plan: &Plan, sink: &str, target: Option<&str>) -> String {
    fn visit(plan: &Plan, nodes: &mut Vec<Value>) -> usize {
        let inputs: Vec<_> = plan
            .inputs()
            .iter()
            .map(|child| visit(child, nodes))
            .collect();
        let kind = match plan {
            Plan::Scan(_) => "scan",
            Plan::Memory(_) => "memory",
            Plan::Filter { .. } => "filter",
            Plan::Project { .. } => "project",
            Plan::Sort { .. } => "sort",
            Plan::Limit { .. } => "limit",
            Plan::Group { .. } => "group",
            Plan::Aggregate { .. } => "aggregate",
            Plan::Join(_) => "join",
            Plan::Window { .. } => "window",
            Plan::Union { .. } => "union",
            Plan::Unpivot { .. } => "unpivot",
            Plan::Explode { .. } => "explode",
        };
        let id = nodes.len();
        let schema = plan.schema();
        let columns: Vec<_> = schema.names().map(|name| name.as_ref()).collect();
        let mut node = json!({"id":id,"operation":kind,"inputs":inputs,"columns":columns});
        if let Plan::Scan(scan) = plan {
            node["format"] = json!(scan.format.name());
            if !matches!(scan.format, Format::Postgres | Format::Mysql) {
                node["path"] = json!(scan.display_path.as_ref());
            }
        }
        nodes.push(node);
        id
    }
    let mut nodes = Vec::new();
    let root = visit(plan, &mut nodes);
    let target = target.filter(|name| matches!(source::server(name), Ok(None)));
    format!(
        "{}\n",
        json!({"sink":sink,"path":target,"root":root,"nodes":nodes})
    )
}
