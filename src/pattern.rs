//! 零依赖的轻量模式匹配引擎：同时支持 glob（文件名）与正则子集（内容）。
//! 设计目标：快、可预测、无外部 crate，便于离线构建。

#[derive(Clone, Debug)]
enum ClassItem {
    Range(char, char),
    Digit,
    NotDigit,
    Word,
    NotWord,
    Space,
    NotSpace,
}

#[derive(Clone, Debug)]
struct CharClass {
    negated: bool,
    items: Vec<ClassItem>,
}

impl CharClass {
    fn matches(&self, c: char, icase: bool) -> bool {
        let folded = if icase { c.to_ascii_lowercase() } else { c };
        let mut hit = false;
        for item in &self.items {
            let matched = match item {
                ClassItem::Range(a, b) => {
                    let (lo, hi) = if icase {
                        (a.to_ascii_lowercase(), b.to_ascii_lowercase())
                    } else {
                        (*a, *b)
                    };
                    folded >= lo && folded <= hi
                }
                ClassItem::Digit => c.is_ascii_digit(),
                ClassItem::NotDigit => !c.is_ascii_digit(),
                ClassItem::Word => c.is_ascii_alphanumeric() || c == '_',
                ClassItem::NotWord => !(c.is_ascii_alphanumeric() || c == '_'),
                ClassItem::Space => c.is_ascii_whitespace(),
                ClassItem::NotSpace => !c.is_ascii_whitespace(),
            };
            if matched {
                hit = true;
                break;
            }
        }
        if self.negated { !hit } else { hit }
    }
}

#[derive(Clone, Debug)]
enum Atom {
    Lit(char),
    Any,
    Class(CharClass),
}

impl Atom {
    fn matches(&self, c: char, icase: bool) -> bool {
        match self {
            Atom::Lit(expected) => {
                if icase {
                    expected.to_ascii_lowercase() == c.to_ascii_lowercase()
                } else {
                    *expected == c
                }
            }
            Atom::Any => c != '\n',
            Atom::Class(class) => class.matches(c, icase),
        }
    }
}

#[derive(Clone, Debug)]
enum Node {
    Start,
    End,
    Repeat {
        atom: Atom,
        min: usize,
        max: Option<usize>, // None = 无限
    },
}

/// 编译后的模式。`find` 用于文本搜索，`is_full_match` 用于 glob 全名匹配。
#[derive(Clone, Debug)]
pub struct Pattern {
    nodes: Vec<Node>,
    #[allow(dead_code)]
    anchored_start: bool,
    icase: bool,
    #[allow(dead_code)]
    source: String,
}

impl Pattern {
    /// 编译 glob：`*` 任意字符（含路径分隔符）、`?` 单字符、`[abc]` / `[!a-z]` 字符类、`\` 转义。
    /// 自动在末尾追加 End，确保 `is_full_match` 是完整匹配。
    pub fn glob(source: &str, icase: bool) -> Result<Self, String> {
        let mut parser = Parser::new(source, true);
        let mut nodes = parser.parse()?;
        nodes.push(Node::End);
        Ok(Self {
            nodes,
            anchored_start: true,
            icase,
            source: source.to_owned(),
        })
    }

    /// 编译正则子集：`^ $ . * + ? [] [^] \d \w \s \D \W \S \转义`。
    /// 不支持分组与分支（`(a|b)`），这是为速度与零依赖做的取舍。
    #[allow(dead_code)]
    pub fn regex(source: &str, icase: bool) -> Result<Self, String> {
        let mut parser = Parser::new(source, false);
        let nodes = parser.parse()?;
        let anchored = matches!(nodes.first(), Some(Node::Start));
        Ok(Self {
            nodes,
            anchored_start: anchored,
            icase,
            source: source.to_owned(),
        })
    }

    #[allow(dead_code)]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// 返回首个匹配的 (起始字符下标, 结束字符下标)。
    #[allow(dead_code)]
    pub fn find(&self, text: &str) -> Option<(usize, usize)> {
        let chars: Vec<char> = text.chars().collect();
        if self.anchored_start {
            return self.match_at(0, &chars).map(|end| (0, end));
        }
        for start in 0..=chars.len() {
            if let Some(end) = self.match_at(start, &chars) {
                return Some((start, end));
            }
        }
        None
    }

    /// 完整匹配（glob 场景）。
    pub fn is_full_match(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        matches!(self.match_at(0, &chars), Some(end) if end == chars.len())
    }

    fn match_at(&self, pos: usize, text: &[char]) -> Option<usize> {
        self.match_seq(0, text, pos)
    }

    fn match_seq(&self, ni: usize, text: &[char], pos: usize) -> Option<usize> {
        if ni == self.nodes.len() {
            return Some(pos);
        }
        match &self.nodes[ni] {
            Node::Start => {
                if pos == 0 {
                    self.match_seq(ni + 1, text, pos)
                } else {
                    None
                }
            }
            Node::End => {
                if pos == text.len() {
                    self.match_seq(ni + 1, text, pos)
                } else {
                    None
                }
            }
            Node::Repeat { atom, min, max } => {
                let limit = max.unwrap_or(usize::MAX).min(text.len());
                let mut ends = Vec::with_capacity(limit.saturating_add(1).min(1024));
                let mut cursor = pos;
                while ends.len() < limit && cursor < text.len() && atom.matches(text[cursor], self.icase) {
                    cursor += 1;
                    ends.push(cursor);
                }
                if ends.len() < *min {
                    return None;
                }
                // 贪婪回溯：优先最长匹配。
                for count in (*min..=ends.len()).rev() {
                    let next_pos = if count == 0 { pos } else { ends[count - 1] };
                    if let Some(end) = self.match_seq(ni + 1, text, next_pos) {
                        return Some(end);
                    }
                }
                None
            }
        }
    }
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    glob: bool,
    nodes: Vec<Node>,
}

impl Parser {
    fn new(source: &str, glob: bool) -> Self {
        Self {
            chars: source.chars().collect(),
            pos: 0,
            glob,
            nodes: Vec::new(),
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn advance(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    fn parse(&mut self) -> Result<Vec<Node>, String> {
        while let Some(c) = self.peek() {
            if self.glob {
                self.parse_glob_char(c)?;
            } else {
                self.parse_regex_char(c)?;
            }
        }
        Ok(std::mem::take(&mut self.nodes))
    }

    fn push_lit(&mut self, c: char) {
        self.nodes.push(Node::Repeat {
            atom: Atom::Lit(c),
            min: 1,
            max: Some(1),
        });
    }

    fn push_atom(&mut self, atom: Atom, min: usize, max: Option<usize>) {
        self.nodes.push(Node::Repeat { atom, min, max });
    }

    fn parse_glob_char(&mut self, c: char) -> Result<(), String> {
        match c {
            '*' => {
                // `**/` 表示跨零层或多层子目录，等价于可省略的路径段。
                if self.chars.get(self.pos + 1) == Some(&'*')
                    && self.chars.get(self.pos + 2) == Some(&'/')
                {
                    self.advance();
                    self.advance();
                    self.advance();
                    self.push_atom(Atom::Any, 0, None);
                } else {
                    self.advance();
                    self.push_atom(Atom::Any, 0, None);
                }
            }
            '?' => {
                self.advance();
                self.push_atom(Atom::Any, 1, Some(1));
            }
            '[' => {
                self.advance();
                let class = self.parse_class()?;
                self.push_atom(Atom::Class(class), 1, Some(1));
            }
            '\\' => {
                self.advance();
                match self.advance() {
                    Some(next) => self.push_lit(next),
                    None => self.push_lit('\\'),
                }
            }
            _ => {
                self.advance();
                self.push_lit(c);
            }
        }
        Ok(())
    }

    fn parse_regex_char(&mut self, c: char) -> Result<(), String> {
        match c {
            '^' => {
                self.advance();
                self.nodes.push(Node::Start);
            }
            '$' => {
                self.advance();
                self.nodes.push(Node::End);
            }
            '.' => {
                self.advance();
                self.push_atom(Atom::Any, 1, Some(1));
            }
            '[' => {
                self.advance();
                let class = self.parse_class()?;
                self.push_atom(Atom::Class(class), 1, Some(1));
            }
            '\\' => {
                self.advance(); // 吃掉反斜杠
                match self.advance() {
                    Some(esc @ ('d' | 'w' | 's' | 'D' | 'W' | 'S')) => {
                        let item = match esc {
                            'd' => ClassItem::Digit,
                            'w' => ClassItem::Word,
                            's' => ClassItem::Space,
                            'D' => ClassItem::NotDigit,
                            'W' => ClassItem::NotWord,
                            _ => ClassItem::NotSpace,
                        };
                        self.nodes.push(Node::Repeat {
                            atom: Atom::Class(CharClass {
                                negated: false,
                                items: vec![item],
                            }),
                            min: 1,
                            max: Some(1),
                        });
                    }
                    Some(next) => self.push_lit(next),
                    None => return Err("正则以孤立的反斜杠结尾".to_owned()),
                }
            }
            '*' | '+' | '?' => {
                self.advance();
                let last = self.nodes.last_mut().ok_or_else(|| {
                    format!("量词 '{c}' 前没有可重复的原子")
                })?;
                match last {
                    Node::Repeat { min, max, .. } => match c {
                        '*' => {
                            *min = 0;
                            *max = None;
                        }
                        '+' => {
                            *min = 1;
                            *max = None;
                        }
                        _ => {
                            *min = 0;
                            *max = Some(1);
                        }
                    },
                    Node::Start | Node::End => {
                        return Err(format!("量词 '{c}' 不能作用于锚点"));
                    }
                }
            }
            _ => {
                self.advance();
                self.push_lit(c);
            }
        }
        Ok(())
    }

    fn parse_class(&mut self) -> Result<CharClass, String> {
        let mut negated = false;
        if matches!(self.peek(), Some('!') | Some('^')) {
            negated = true;
            self.advance();
        }
        let mut items = Vec::new();
        let mut first = true;
        while let Some(c) = self.peek() {
            if c == ']' && !first {
                self.advance();
                return Ok(CharClass { negated, items });
            }
            first = false;
            if c == '\\' {
                self.advance();
                match self.advance() {
                    Some('d') => items.push(ClassItem::Digit),
                    Some('w') => items.push(ClassItem::Word),
                    Some('s') => items.push(ClassItem::Space),
                    Some('D') => items.push(ClassItem::NotDigit),
                    Some('W') => items.push(ClassItem::NotWord),
                    Some('S') => items.push(ClassItem::NotSpace),
                    Some(x) => items.push(ClassItem::Range(x, x)),
                    None => return Err("字符类以孤立的反斜杠结尾".to_owned()),
                }
                continue;
            }
            self.advance();
            if self.peek() == Some('-') && self.chars.get(self.pos + 1).copied() != Some(']') {
                self.advance(); // 吃掉 '-'
                let hi = self.advance().ok_or_else(|| "字符类范围不完整".to_owned())?;
                if c > hi {
                    return Err(format!("字符类范围 {c}-{hi} 逆序"));
                }
                items.push(ClassItem::Range(c, hi));
            } else {
                items.push(ClassItem::Range(c, c));
            }
        }
        Err("字符类缺少右方括号 ]".to_owned())
    }
}

/// 把字面文本转义成等价正则，供 `--content` 默认字面模式复用同一引擎。
#[allow(dead_code)]
pub fn escape_regex(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for c in text.chars() {
        if matches!(c, '\\' | '^' | '$' | '.' | '*' | '+' | '?' | '[' | ']' | '{' | '}') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_basic() {
        let p = Pattern::glob("*.rs", false).unwrap();
        assert!(p.is_full_match("main.rs"));
        assert!(!p.is_full_match("main.txt"));
        let q = Pattern::glob("src/**/*.rs", false).unwrap();
        assert!(q.is_full_match("src/a/b.rs"));
        assert!(q.is_full_match("src/deep.rs")); // **/ 可匹配零层目录
        assert!(!q.is_full_match("src/a/b.txt"));
    }

    #[test]
    fn glob_class_and_case() {
        let p = Pattern::glob("[!a]*.txt", true).unwrap();
        assert!(p.is_full_match("B.TXT"));
        assert!(!p.is_full_match("a.txt"));
    }

    #[test]
    fn regex_find_and_anchors() {
        let p = Pattern::regex("h.llo", false).unwrap();
        assert_eq!(p.find("say hello there"), Some((4, 9)));
        let a = Pattern::regex("^abc", false).unwrap();
        assert_eq!(a.find("abc end"), Some((0, 3)));
        assert_eq!(a.find("xabc"), None);
    }

    #[test]
    fn regex_classes_and_quantifiers() {
        let p = Pattern::regex(r"\d+-\w+", false).unwrap();
        assert_eq!(p.find("id=42-abc!"), Some((3, 9)));
        let q = Pattern::regex("[A-Z]{2}", false).unwrap();
        // 不支持花括号量词：应被当作字面字符，不会误匹配。
        assert_eq!(q.find("AB"), None);
    }

    #[test]
    fn escaped_literal_pattern() {
        let p = Pattern::regex(&escape_regex("a.b*"), false).unwrap();
        assert_eq!(p.find("xx a.b* yy"), Some((3, 7)));
        assert_eq!(p.find("axxb"), None);
    }
}
