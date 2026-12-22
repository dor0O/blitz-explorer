//! Сравнение файлов по ключам. YAML, XML, JSON, KeyedArchive и SC2 приводятся к одному
//! дереву, а два дерева сравниваются: что добавлено, что убрано, что изменилось.
//! Прочий текст сравнивается построчно.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use yaml_rust2::parser::{Event, Parser};

use crate::dump::Kind;
use crate::json::Json;
use crate::ka::{self, KeyedArchive, Value};
use crate::{json, sc2, util, vfs};

/// Глубже этого настоящие файлы не бывают; предел защищает от переполнения стека.
const MAX_DEPTH: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Leaf(String),
    /// Порядок сохраняется, повторы ключей разрешены (в XML они обычны).
    Map(Vec<(String, Node)>),
    List(Vec<Node>),
}

/// Дерево файла, если у формата есть ключи. `None` — сравнивать по ключам нечего.
pub fn parse(name: &str, data: &[u8], kind: Kind) -> Option<Result<Node, String>> {
    Some(match kind {
        Kind::KeyedArchive => ka::parse(data).map(|a| from_archive(&a)).map_err(|e| e.to_string()),
        Kind::Sc2 => sc2::parse(data).map(|f| from_sc2(&f)).map_err(|e| e.to_string()),
        Kind::Text | Kind::Sprite => {
            let text = util::decode_text(data);
            match vfs::ext_of(name).as_str() {
                "yaml" | "yml" => from_yaml(&text),
                "xml" => from_xml(&text),
                "json" => json::parse(text.as_bytes()).map(|j| from_json(&j)),
                _ => Ok(from_lines(&text)),
            }
        }
        _ => return None,
    })
}

/// Построчно: для текста без ключей и для YAML/XML, которые не удалось разобрать.
pub fn from_lines(text: &str) -> Node {
    Node::List(text.lines().map(|l| Node::Leaf(l.trim_end().to_string())).collect())
}

enum Open {
    Map(Vec<(String, Node)>, Option<String>),
    List(Vec<Node>),
}

pub fn from_yaml(text: &str) -> Result<Node, String> {
    let mut parser = Parser::new_from_str(text);
    let mut stack: Vec<Open> = Vec::new();
    let mut docs: Vec<Node> = Vec::new();
    loop {
        let (event, mark) = parser.next_token().map_err(|e| format!("YAML, строка {}: {}", e.marker().line(), e.info()))?;
        let done = match event {
            Event::StreamEnd => break,
            Event::Scalar(s, ..) => Node::Leaf(s),
            // Ссылка на якорь: в файлах игры не встречается, раскрывать незачем.
            Event::Alias(id) => Node::Leaf(format!("*{id}")),
            Event::SequenceStart(..) | Event::MappingStart(..) => {
                if stack.len() >= MAX_DEPTH {
                    return Err(format!("YAML, строка {}: слишком глубокая вложенность", mark.line()));
                }
                stack.push(if matches!(event, Event::SequenceStart(..)) { Open::List(Vec::new()) } else { Open::Map(Vec::new(), None) });
                continue;
            }
            Event::SequenceEnd | Event::MappingEnd => match stack.pop() {
                Some(Open::Map(items, _)) => Node::Map(items),
                Some(Open::List(items)) => Node::List(items),
                None => continue,
            },
            _ => continue,
        };
        match stack.last_mut() {
            None => docs.push(done),
            Some(Open::List(items)) => items.push(done),
            Some(Open::Map(items, key)) => match key.take() {
                Some(k) => items.push((k, done)),
                None => *key = Some(done.brief(200)),
            },
        }
    }
    Ok(if docs.len() == 1 { docs.remove(0) } else { Node::List(docs) })
}

pub fn from_xml(text: &str) -> Result<Node, String> {
    fn conv(n: roxmltree::Node, depth: usize) -> Result<Node, String> {
        if depth > MAX_DEPTH {
            return Err("XML: слишком глубокая вложенность".into());
        }
        let text: String = n.children().filter(|c| c.is_text()).filter_map(|c| c.text()).collect();
        let text = text.trim();
        if n.attributes().len() == 0 && !n.children().any(|c| c.is_element()) {
            return Ok(Node::Leaf(text.to_string()));
        }
        let mut m: Vec<(String, Node)> = n.attributes().map(|a| (format!("@{}", a.name()), Node::Leaf(a.value().to_string()))).collect();
        if !text.is_empty() {
            m.push(("#text".into(), Node::Leaf(text.to_string())));
        }
        for c in n.children().filter(|c| c.is_element()) {
            m.push((c.tag_name().name().to_string(), conv(c, depth + 1)?));
        }
        Ok(Node::Map(m))
    }
    let doc = roxmltree::Document::parse(text).map_err(|e| format!("XML: {e}"))?;
    conv(doc.root_element(), 0)
}

pub fn from_json(j: &Json) -> Node {
    match j {
        Json::Null => Node::Leaf("null".into()),
        Json::Bool(b) => Node::Leaf(b.to_string()),
        Json::Num(n) => Node::Leaf(n.to_string()),
        Json::Str(s) => Node::Leaf(s.clone()),
        Json::Arr(v) => Node::List(v.iter().map(from_json).collect()),
        Json::Obj(v) => Node::Map(v.iter().map(|(k, x)| (k.clone(), from_json(x))).collect()),
    }
}

pub fn from_archive(a: &KeyedArchive) -> Node {
    Node::Map(a.entries.iter().map(|(k, v)| (k.clone(), from_value(v))).collect())
}

fn from_value(v: &Value) -> Node {
    match v {
        Value::Archive(a) => from_archive(a),
        Value::Vector(items) => Node::List(items.iter().map(from_value).collect()),
        Value::ByteArray(b) => match b.starts_with(b"KA").then(|| ka::parse(b)) {
            Some(Ok(a)) => from_archive(&a),
            _ if b.len() <= 16 => Node::Leaf(v.short()),
            // Длинные данные различаем по контрольной сумме.
            _ => Node::Leaf(format!("{} байт, CRC32 {:08X}", b.len(), crc32fast::hash(b))),
        },
        Value::String(s) | Value::FastName(s) | Value::FilePath(s) | Value::WideString(s) => Node::Leaf(s.clone()),
        other => Node::Leaf(other.short()),
    }
}

fn from_sc2(f: &sc2::Sc2File) -> Node {
    // «#id» — внутренний номер узла: при каждом сохранении сцены он другой.
    let node = |a: &KeyedArchive| Node::Map(a.entries.iter().filter(|(k, _)| k != "#id").map(|(k, v)| (k.clone(), from_value(v))).collect());
    let list = |v: &[KeyedArchive]| Node::List(v.iter().map(node).collect());
    let mut m = vec![("версия".to_string(), Node::Leaf(f.version.to_string())), ("#dataNodes".to_string(), list(&f.data_nodes)), ("#hierarchy".to_string(), list(&f.hierarchy))];
    m.extend(f.extra.iter().map(|(k, v)| (k.clone(), from_value(v))));
    Node::Map(m)
}

/// Числа игры пишутся с шестью знаками: «300.000000» и «300» — одно и то же.
fn norm(s: &str) -> &str {
    match s.rsplit_once('.') {
        Some((a, b)) if b.len() == 6 && b.bytes().all(|c| c.is_ascii_digit()) && a.trim_start_matches('-').bytes().all(|c| c.is_ascii_digit()) => s.trim_end_matches('0').trim_end_matches('.'),
        _ => s,
    }
}

impl Node {
    fn is_empty(&self) -> bool {
        match self {
            Node::Leaf(s) => s.is_empty() || s == "~" || s == "null",
            Node::Map(m) => m.is_empty(),
            Node::List(v) => v.is_empty(),
        }
    }

    fn hash_into(&self, h: &mut impl Hasher) {
        match self {
            Node::Leaf(s) => (0u8, norm(s)).hash(h),
            Node::Map(m) => {
                (1u8, m.len()).hash(h);
                for (k, v) in m {
                    k.hash(h);
                    v.hash_into(h);
                }
            }
            Node::List(v) => {
                (2u8, v.len()).hash(h);
                for x in v {
                    x.hash_into(h);
                }
            }
        }
    }

    fn hash64(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.hash_into(&mut h);
        h.finish()
    }

    /// Одной строкой, не длиннее `max` знаков.
    pub fn brief(&self, max: usize) -> String {
        fn put(n: &Node, out: &mut String, max: usize) {
            // Байтов не меньше, чем знаков: четырёхкратный запас хватает с головой.
            if out.len() > max * 4 {
                return;
            }
            match n {
                Node::Leaf(s) => out.extend(s.chars().take(max + 1).map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c })),
                Node::Map(m) => {
                    out.push('{');
                    for (i, (k, v)) in m.iter().enumerate() {
                        out.push_str(if i > 0 { ", " } else { "" });
                        out.push_str(k);
                        out.push_str(": ");
                        put(v, out, max);
                    }
                    out.push('}');
                }
                Node::List(v) => {
                    out.push('[');
                    for (i, x) in v.iter().enumerate() {
                        out.push_str(if i > 0 { ", " } else { "" });
                        put(x, out, max);
                    }
                    out.push(']');
                }
            }
        }
        let mut s = String::new();
        put(self, &mut s, max);
        match s.char_indices().nth(max) {
            Some((i, _)) => format!("{}…", &s[..i]),
            None => s,
        }
    }

    /// Обойти все значения.
    pub fn leaves<'a>(&'a self, f: &mut dyn FnMut(&'a str)) {
        match self {
            Node::Leaf(s) => f(s),
            Node::Map(m) => m.iter().for_each(|(_, v)| v.leaves(f)),
            Node::List(v) => v.iter().for_each(|x| x.leaves(f)),
        }
    }

    /// Имя элемента списка: по нему он узнаётся, даже если сместился.
    fn label(&self) -> Option<String> {
        const NAMES: [&str; 15] = ["name", "Name", "@name", "materialName", "##name", "id", "@id", "@key", "@index", "path", "@path", "selector", "selectors", "kind", "class"];
        let Node::Map(m) = self else { return None };
        NAMES.iter().find_map(|k| {
            let v = &m.iter().find(|(kk, v)| kk == k && !v.is_empty())?.1;
            matches!(v, Node::Leaf(_)).then(|| v.brief(80))
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    Added,
    Removed,
    Changed,
    Order,
}

/// Одно отличие нового файла от старого.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub what: What,
    pub path: String,
    pub old: String,
    pub new: String,
}

/// Чем `new` отличается от `old`. Значения в отчёте не длиннее `max` знаков.
pub fn diff(old: &Node, new: &Node, max: usize) -> Vec<Change> {
    let mut d = Differ { out: Vec::new(), max };
    d.node("", old, new);
    d.out
}

struct Differ {
    out: Vec<Change>,
    max: usize,
}

impl Differ {
    fn push(&mut self, what: What, path: &str, old: Option<&Node>, new: Option<&Node>) {
        let path = if path.is_empty() { "(весь файл)" } else { path }.to_string();
        let text = |n: Option<&Node>| n.map(|n| n.brief(self.max)).unwrap_or_default();
        let c = Change { what, path, old: text(old), new: text(new) };
        self.out.push(c);
    }

    fn node(&mut self, path: &str, a: &Node, b: &Node) {
        match (a, b) {
            (Node::Leaf(x), Node::Leaf(y)) if x == y || norm(x) == norm(y) => {}
            (Node::Map(x), Node::Map(y)) => self.map(path, x, y),
            (Node::List(x), Node::List(y)) => self.items(path, &x.iter().collect::<Vec<_>>(), &y.iter().collect::<Vec<_>>()),
            _ if a.is_empty() && b.is_empty() => {}
            _ => self.push(What::Changed, path, Some(a), Some(b)),
        }
    }

    fn map(&mut self, path: &str, a: &[(String, Node)], b: &[(String, Node)]) {
        let mut keys: Vec<&str> = Vec::new();
        let mut vals: HashMap<&str, (Vec<&Node>, Vec<&Node>)> = HashMap::new();
        for (side, items) in [a, b].into_iter().enumerate() {
            for (k, v) in items {
                let e = vals.entry(k).or_insert_with(|| {
                    keys.push(k);
                    Default::default()
                });
                if side == 0 { &mut e.0 } else { &mut e.1 }.push(v);
            }
        }
        for k in keys {
            let p = if path.is_empty() { k.to_string() } else { format!("{path}.{k}") };
            let (x, y) = &vals[k];
            match (x.as_slice(), y.as_slice()) {
                ([x], [y]) => self.node(&p, x, y),
                ([], [y]) => self.push(What::Added, &p, None, Some(y)),
                ([x], []) => self.push(What::Removed, &p, Some(x), None),
                (x, y) => self.items(&p, x, y),
            }
        }
    }

    /// Списки: элементы с именем сопоставляются по имени, остальные — по содержимому,
    /// а что не нашло пары — по порядку.
    fn items(&mut self, path: &str, a: &[&Node], b: &[&Node]) {
        // Имя элемента с номером повтора: два «Icon» подряд — это «Icon» и «Icon #2».
        let labels = |v: &[&Node]| -> Vec<Option<String>> {
            let mut seen: HashMap<String, usize> = HashMap::new();
            v.iter()
                .map(|n| {
                    let l = n.label()?;
                    let k = seen.entry(l.clone()).or_default();
                    *k += 1;
                    Some(if *k > 1 { format!("{l} #{k}") } else { l })
                })
                .collect()
        };
        let (la, lb) = (labels(a), labels(b));
        let mut pair: Vec<Option<usize>> = vec![None; b.len()];
        let mut used = vec![false; a.len()];
        let by_name: HashMap<&str, usize> = la.iter().enumerate().filter_map(|(i, l)| Some((l.as_deref()?, i))).collect();
        for (j, l) in lb.iter().enumerate() {
            if let Some(&i) = l.as_deref().and_then(|l| by_name.get(l)) {
                pair[j] = Some(i);
                used[i] = true;
            }
        }
        let mut by_hash: HashMap<u64, std::collections::VecDeque<usize>> = HashMap::new();
        for i in (0..a.len()).filter(|&i| la[i].is_none()) {
            by_hash.entry(a[i].hash64()).or_default().push_back(i);
        }
        for j in (0..b.len()).filter(|&j| lb[j].is_none()) {
            if let Some(i) = by_hash.get_mut(&b[j].hash64()).and_then(|q| q.pop_front()) {
                pair[j] = Some(i);
                used[i] = true;
            }
        }
        // Порядок сверяем по уже найденным парам (дальше пары подобраны наугад).
        let found: Vec<usize> = pair.iter().flatten().copied().collect();
        let mut rest = (0..a.len()).filter(|&i| la[i].is_none() && !used[i]).collect::<std::collections::VecDeque<_>>();
        for j in 0..b.len() {
            if pair[j].is_none() && lb[j].is_none() {
                pair[j] = rest.pop_front();
                if let Some(i) = pair[j] {
                    used[i] = true;
                }
            }
        }
        let place = |l: &Option<String>, i: usize| match l {
            Some(l) => format!("{path}[{l}]"),
            None => format!("{path}[{}]", i + 1),
        };
        for i in (0..a.len()).filter(|&i| !used[i]) {
            self.push(What::Removed, &place(&la[i], i), Some(a[i]), None);
        }
        for j in 0..b.len() {
            match pair[j] {
                Some(i) => self.node(&place(&lb[j], j), a[i], b[j]),
                None => self.push(What::Added, &place(&lb[j], j), None, Some(b[j])),
            }
        }
        if found.windows(2).any(|w| w[0] > w[1]) {
            self.push(What::Order, path, None, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(v: &[Change]) -> Vec<String> {
        v.iter()
            .map(|c| match c.what {
                What::Added => format!("+ {}: {}", c.path, c.new),
                What::Removed => format!("- {}: {}", c.path, c.old),
                What::Changed => format!("~ {}: {} -> {}", c.path, c.old, c.new),
                What::Order => format!("порядок {}", c.path),
            })
            .collect()
    }

    #[test]
    fn yaml_changes_by_key() {
        let old = "Prototypes:\n-   class: \"UIControl\"\n    name: \"Aim\"\n    size: [300.000000, 300.000000]\n    children:\n    -   name: \"A\"\n        visible: true\n    -   name: \"B\"\n        visible: true\n";
        // «B» выше «A», у «A» скрыт, размер другой, у «Aim» появился компонент; «300» = «300.000000».
        let new = "Prototypes:\n-   class: \"UIControl\"\n    name: \"Aim\"\n    size: [300, 250.500000]\n    components: {Bg: {}}\n    children:\n    -   name: \"B\"\n        visible: true\n    -   name: \"A\"\n        visible: false\n";
        let d = diff(&from_yaml(old).unwrap(), &from_yaml(new).unwrap(), 100);
        assert_eq!(
            show(&d),
            [
                "~ Prototypes[Aim].size[2]: 300.000000 -> 250.500000",
                "~ Prototypes[Aim].children[A].visible: true -> false",
                "порядок Prototypes[Aim].children",
                "+ Prototypes[Aim].components: {Bg: {}}",
            ]
        );
        assert!(diff(&from_yaml(old).unwrap(), &from_yaml(old).unwrap(), 100).is_empty());
    }

    #[test]
    fn xml_repeated_tags() {
        let old = "<root><T-34><id>0</id><price>400</price></T-34><wheel><name>W1</name><r>1</r></wheel><wheel><name>W2</name><r>2</r></wheel><group>a b</group><group>c</group></root>";
        let new = "<root><T-34 mod=\"1\"><id>0</id><price>1</price></T-34><wheel><name>W2</name><r>3</r></wheel><group>a b</group><group>d</group><group>e</group></root>";
        let d = diff(&from_xml(old).unwrap(), &from_xml(new).unwrap(), 100);
        assert_eq!(show(&d), ["~ T-34.price: 400 -> 1", "+ T-34.@mod: 1", "- wheel[W1]: {name: W1, r: 1}", "~ wheel[W2].r: 2 -> 3", "~ group[2]: c -> d", "+ group[3]: e"]);
    }

    #[test]
    fn broken_files_give_errors() {
        assert!(from_yaml("a: [1, 2\nb: }").unwrap_err().contains("строка"));
        assert!(from_xml("<root><a></root>").is_err());
        // Очень глубокая вложенность — ошибка, а не переполнение стека.
        assert!(from_yaml(&"[".repeat(5000)).is_err());
        assert!(from_yaml(&(0..300).map(|i| format!("{}a:\n", " ".repeat(i))).collect::<String>()).is_err());
        assert_eq!(from_yaml("").unwrap(), Node::List(vec![]));
        assert_eq!(Node::Leaf("абвгд\nж".into()).brief(5), "абвгд…");
    }

    #[test]
    fn lines_and_json() {
        let d = diff(&from_lines("1\na.webp\n10 10"), &from_lines("1\nb.webp\n10 10\n5"), 50);
        assert_eq!(show(&d), ["~ [2]: a.webp -> b.webp", "+ [4]: 5"]);
        let j = |s: &str| from_json(&json::parse(s.as_bytes()).unwrap());
        assert_eq!(show(&diff(&j("{\"a\":[1,2],\"b\":null}"), &j("{\"a\":[1,3]}"), 50)), ["~ a[2]: 2 -> 3", "- b: null"]);
    }
}
