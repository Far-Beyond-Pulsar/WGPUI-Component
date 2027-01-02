# Tables and task lists

| Left | Center | Right |
|:-----|:------:|------:|
| `a`  | **b**  | [c](https://c.dev) |
| short row |

- [x] done
- [ ] open with *emphasis*

## Nested and loose lists

1. first
   - inner
     1. innermost
   - ~~struck~~
2. second

5. after a blank line

   with a second paragraph

## Footnotes and links

A claim[^Note] with www.b.dev, me@c.dev, https://a.dev/x_(y), <d@e.dev> and [a reference][r].
A hard  
break and a\
second one.

[r]: https://r.dev "Title"
[^Note]: The note.

## Inline HTML

Some <b>bold</b>, <i>italic</i>, <code>code</code> and a<br>break.

<p>A <strong>paragraph</strong> of HTML.</p>

> [!WARNING]
> A callout with `code`.

> A quote
> over two lines.

---

## Code blocks

```rust
fn main() {
    let x = "y"; // comment
}
```

~~~
plain
~~~

    indented code

## Math

Inline $a^2 + b^2$ and \(c_1\) in a line, costs $5 and $10.

$$
\frac{a}{b}

= c
$$

\[
\sum_{i=0}^{n} i
\]

## Mermaid

```mermaid
graph TD
  A[Start] --> B{Choice}
  B -->|yes| C[End]
  B -->|no| A
```

Text after the diagram.
