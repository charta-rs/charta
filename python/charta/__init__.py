"""Charta: Pure-Rust, fragmentation-first HTML+CSS Paged Media to PDF engine.

WeasyPrint-compatible drop-in API:
    from charta import HTML, CSS

    pdf_bytes = HTML(string="<h1>Hello Charta</h1>").write_pdf()
    HTML("invoice.html").write_pdf("invoice.pdf", stylesheets=[CSS(string="@page { size: A4; }")])
"""

from __future__ import annotations

import os
from pathlib import Path
from typing import Any, Callable, IO, Iterable, Mapping, Union, overload

from ._charta import (
    Attachment,
    Bookmark,
    ChartaError,
    Document as _Document,
    Engine as _Engine,
    Page,
    RenderProfile,
    __version__,
    render,
    render_batch,
    render_document as _render_document,
    render_profiled,
)

__all__ = [
    "Attachment",
    "Bookmark",
    "CSS",
    "ChartaError",
    "Document",
    "Engine",
    "HTML",
    "Page",
    "RenderProfile",
    "__version__",
    "render",
    "render_batch",
    "render_document",
    "render_profiled",
]

PathLike = Union[str, os.PathLike[str]]
CssInput = Union["CSS", str, os.PathLike[str]]
ResourceMap = Mapping[str, Union[bytes, str]]
UrlFetcher = Callable[[str], Any]


def _normalize_resources(resources: ResourceMap | None) -> dict[str, bytes | str] | None:
    if resources is None:
        return None
    return dict(resources)


class Engine:
    """Reusable pure-Rust HTML+CSS Paged Media to PDF engine."""

    def __init__(
        self,
        *,
        max_dom_nodes: int | None = None,
        max_pages: int | None = None,
        max_nesting_depth: int | None = None,
    ) -> None:
        self._inner = _Engine(
            max_dom_nodes=max_dom_nodes,
            max_pages=max_pages,
            max_nesting_depth=max_nesting_depth,
        )

    def register_font(self, data: bytes, *, family_name: str | None = None) -> None:
        """Register an in-memory `.ttf`/`.otf`/`.ttc`/`.woff`/`.woff2` font binary."""
        self._inner.register_font(data, family_name=family_name)

    def render(
        self,
        html: str,
        *,
        base_dir: str | None = None,
        stylesheets: list[str] | None = None,
        max_dom_nodes: int | None = None,
        max_pages: int | None = None,
        max_nesting_depth: int | None = None,
        pdf_standard: str | None = None,
        title: str | None = None,
        language: str | None = None,
        author: str | None = None,
        description: str | None = None,
        creation_date: str | None = None,
        attachments: list[Attachment] | None = None,
        resources: ResourceMap | None = None,
        url_fetcher: UrlFetcher | None = None,
    ) -> bytes:
        return self._inner.render(
            html,
            base_dir=base_dir,
            stylesheets=stylesheets,
            max_dom_nodes=max_dom_nodes,
            max_pages=max_pages,
            max_nesting_depth=max_nesting_depth,
            pdf_standard=pdf_standard,
            title=title,
            language=language,
            author=author,
            description=description,
            creation_date=creation_date,
            attachments=attachments,
            resources=_normalize_resources(resources),
            url_fetcher=url_fetcher,
        )

    def render_profiled(
        self,
        html: str,
        *,
        base_dir: str | None = None,
        stylesheets: list[str] | None = None,
        max_dom_nodes: int | None = None,
        max_pages: int | None = None,
        max_nesting_depth: int | None = None,
        pdf_standard: str | None = None,
        title: str | None = None,
        language: str | None = None,
        author: str | None = None,
        description: str | None = None,
        creation_date: str | None = None,
        attachments: list[Attachment] | None = None,
        resources: ResourceMap | None = None,
        url_fetcher: UrlFetcher | None = None,
    ) -> tuple[bytes, RenderProfile]:
        return self._inner.render_profiled(
            html,
            base_dir=base_dir,
            stylesheets=stylesheets,
            max_dom_nodes=max_dom_nodes,
            max_pages=max_pages,
            max_nesting_depth=max_nesting_depth,
            pdf_standard=pdf_standard,
            title=title,
            language=language,
            author=author,
            description=description,
            creation_date=creation_date,
            attachments=attachments,
            resources=_normalize_resources(resources),
            url_fetcher=url_fetcher,
        )

    def render_document(
        self,
        html: str,
        *,
        base_dir: str | None = None,
        stylesheets: Iterable[CssInput] | None = None,
        max_dom_nodes: int | None = None,
        max_pages: int | None = None,
        max_nesting_depth: int | None = None,
        pdf_standard: str | None = None,
        title: str | None = None,
        language: str | None = None,
        author: str | None = None,
        description: str | None = None,
        creation_date: str | None = None,
        attachments: Iterable[Attachment] | None = None,
        resources: ResourceMap | None = None,
        url_fetcher: UrlFetcher | None = None,
    ) -> Document:
        """Lay out and paint HTML into a unified ``charta.Document``."""
        extra_css = _normalize_stylesheets(stylesheets)
        att_list = list(attachments) if attachments is not None else None
        return Document(
            self._inner.render_document(
                html,
                base_dir=base_dir,
                stylesheets=extra_css,
                max_dom_nodes=max_dom_nodes,
                max_pages=max_pages,
                max_nesting_depth=max_nesting_depth,
                pdf_standard=pdf_standard,
                title=title,
                language=language,
                author=author,
                description=description,
                creation_date=creation_date,
                attachments=att_list,
                resources=_normalize_resources(resources),
                url_fetcher=url_fetcher,
            )
        )

    def render_batch(
        self,
        htmls: list[str],
        *,
        base_dir: str | None = None,
        stylesheets: list[str] | None = None,
        max_dom_nodes: int | None = None,
        max_pages: int | None = None,
        max_nesting_depth: int | None = None,
        pdf_standard: str | None = None,
        title: str | None = None,
        language: str | None = None,
        author: str | None = None,
        description: str | None = None,
        creation_date: str | None = None,
        attachments: list[Attachment] | None = None,
        resources: ResourceMap | None = None,
        url_fetcher: UrlFetcher | None = None,
    ) -> list[bytes]:
        return self._inner.render_batch(
            htmls,
            base_dir=base_dir,
            stylesheets=stylesheets,
            max_dom_nodes=max_dom_nodes,
            max_pages=max_pages,
            max_nesting_depth=max_nesting_depth,
            pdf_standard=pdf_standard,
            title=title,
            language=language,
            author=author,
            description=description,
            creation_date=creation_date,
            attachments=attachments,
            resources=_normalize_resources(resources),
            url_fetcher=url_fetcher,
        )


class Document:
    """WeasyPrint-compatible laid-out document supporting page inspection, slicing, merging, and overlays."""

    def __init__(self, inner: _Document) -> None:
        self._inner = inner

    @property
    def pages(self) -> list[Page]:
        return self._inner.pages

    @property
    def page_count(self) -> int:
        return self._inner.page_count

    @property
    def bookmarks(self) -> list[Bookmark]:
        return self._inner.bookmarks

    @property
    def metadata(self) -> dict[str, object]:
        return self._inner.metadata

    @property
    def pdf_standard(self) -> str:
        return self._inner.pdf_standard

    def copy(self, pages: Iterable[Page | int] | None = None) -> Document:
        """Return a new Document containing the selected/reordered pages (or all pages)."""
        if pages is None:
            return Document(self._inner.copy(None))
        return Document(self._inner.copy(list(pages)))

    def overlay(self, overlay: Document | _Document, *, background: bool = False) -> Document:
        """Stamp ``overlay`` onto every page of this Document (cycling modulo overlay page count).

        Pass ``background=True`` for letterheads/stationery behind page content, or
        ``background=False`` (default) for foreground watermarks and stamps.
        """
        raw_overlay = overlay._inner if isinstance(overlay, Document) else overlay
        return Document(self._inner.overlay(raw_overlay, background=background))

    def to_pdf(self) -> bytes:
        """Serialize this Document to deterministic PDF bytes."""
        return self._inner.to_pdf()

    @overload
    def write_pdf(self, target: None = None) -> bytes: ...

    @overload
    def write_pdf(self, target: PathLike | IO[bytes]) -> None: ...

    def write_pdf(self, target: PathLike | IO[bytes] | None = None) -> bytes | None:
        """Serialize this Document to PDF bytes, a file path, or a binary file-like object."""
        pdf_bytes = self._inner.to_pdf()
        if target is None:
            return pdf_bytes
        if hasattr(target, "write"):
            target.write(pdf_bytes)  # type: ignore[union-attr]
            return None
        Path(target).write_bytes(pdf_bytes)  # type: ignore[arg-type]
        return None

    @classmethod
    def merge(cls, docs: Iterable[Document | _Document]) -> Document:
        """Merge multiple Document objects into a single multi-document PDF representation."""
        raw_docs = [d._inner if isinstance(d, Document) else d for d in docs]
        return cls(_Document.merge(raw_docs))

    def __repr__(self) -> str:
        return repr(self._inner)


def render_document(
    html: str,
    *,
    base_dir: str | None = None,
    stylesheets: Iterable[CssInput] | None = None,
    max_dom_nodes: int | None = None,
    max_pages: int | None = None,
    max_nesting_depth: int | None = None,
    pdf_standard: str | None = None,
    title: str | None = None,
    language: str | None = None,
    author: str | None = None,
    description: str | None = None,
    creation_date: str | None = None,
    attachments: Iterable[Attachment] | None = None,
    resources: ResourceMap | None = None,
    url_fetcher: UrlFetcher | None = None,
) -> Document:
    """One-shot helper returning a laid-out, sliceable, mergeable ``Document``."""
    extra_css = _normalize_stylesheets(stylesheets)
    att_list = list(attachments) if attachments is not None else None
    return Document(
        _render_document(
            html,
            base_dir=base_dir,
            stylesheets=extra_css,
            max_dom_nodes=max_dom_nodes,
            max_pages=max_pages,
            max_nesting_depth=max_nesting_depth,
            pdf_standard=pdf_standard,
            title=title,
            language=language,
            author=author,
            description=description,
            creation_date=creation_date,
            attachments=att_list,
            resources=_normalize_resources(resources),
            url_fetcher=url_fetcher,
        )
    )


class CSS:
    """An external or in-memory CSS stylesheet compatible with ``HTML.write_pdf(stylesheets=[...])``."""

    def __init__(
        self,
        guess: PathLike | None = None,
        *,
        filename: PathLike | None = None,
        string: str | bytes | None = None,
        encoding: str = "utf-8",
    ) -> None:
        sources = sum(x is not None for x in (guess, filename, string))
        if sources != 1:
            raise TypeError("CSS() requires exactly one of `guess`, `filename`, or `string`")

        if string is not None:
            self.text = string.decode(encoding) if isinstance(string, bytes) else string
        else:
            path = Path(filename if filename is not None else guess)  # type: ignore[arg-type]
            self.text = path.read_text(encoding=encoding)

    def __repr__(self) -> str:
        return f"CSS(len={len(self.text)})"


def _normalize_stylesheets(stylesheets: Iterable[CssInput] | None) -> list[str] | None:
    if stylesheets is None:
        return None
    out: list[str] = []
    for sheet in stylesheets:
        if isinstance(sheet, CSS):
            out.append(sheet.text)
        elif isinstance(sheet, os.PathLike):
            out.append(Path(sheet).read_text(encoding="utf-8"))
        elif isinstance(sheet, str):
            # Treat existing file path as file, otherwise raw CSS text.
            p = Path(sheet)
            if "\n" not in sheet and "{" not in sheet and p.is_file():
                out.append(p.read_text(encoding="utf-8"))
            else:
                out.append(sheet)
        else:
            raise TypeError(f"Unsupported stylesheet type: {type(sheet).__name__}")
    return out


def _resolve_base_dir(base_url: PathLike | None) -> str | None:
    if base_url is None:
        return None
    raw = os.fspath(base_url)
    if raw.startswith("file://"):
        from urllib.parse import unquote, urlparse

        parsed = urlparse(raw)
        path_str = unquote(parsed.path)
        # Strip leading slash before Windows drive letter (e.g. /C:/...)
        if os.name == "nt" and len(path_str) >= 3 and path_str[0] == "/" and path_str[2] == ":":
            path_str = path_str[1:]
        p = Path(path_str)
    else:
        p = Path(raw)
    return str(p.parent if p.is_file() else p)


class HTML:
    """WeasyPrint-compatible HTML document wrapper backed by the pure-Rust Charta engine."""

    def __init__(
        self,
        guess: PathLike | IO[str] | IO[bytes] | None = None,
        *,
        filename: PathLike | None = None,
        file_obj: IO[str] | IO[bytes] | None = None,
        string: str | bytes | None = None,
        base_url: PathLike | None = None,
        encoding: str = "utf-8",
        url_fetcher: UrlFetcher | None = None,
        resources: ResourceMap | None = None,
    ) -> None:
        sources = sum(x is not None for x in (guess, filename, file_obj, string))
        if sources != 1:
            raise TypeError(
                "HTML() requires exactly one of `guess`, `filename`, `file_obj`, or `string`"
            )

        self.base_dir: str | None = _resolve_base_dir(base_url)
        self.url_fetcher: UrlFetcher | None = url_fetcher
        self.resources: dict[str, bytes | str] | None = _normalize_resources(resources)

        if string is not None:
            self.html = string.decode(encoding) if isinstance(string, bytes) else string
        elif file_obj is not None:
            raw = file_obj.read()
            self.html = raw.decode(encoding) if isinstance(raw, bytes) else raw
        elif filename is not None:
            path = Path(filename)
            self.html = path.read_text(encoding=encoding)
            if self.base_dir is None:
                self.base_dir = str(path.resolve().parent)
        else:
            assert guess is not None
            if hasattr(guess, "read"):
                raw = guess.read()  # type: ignore[union-attr]
                self.html = raw.decode(encoding) if isinstance(raw, bytes) else raw
            else:
                path = Path(guess)  # type: ignore[arg-type]
                self.html = path.read_text(encoding=encoding)
                if self.base_dir is None:
                    self.base_dir = str(path.resolve().parent)

    def _effective_resources(
        self, resources: ResourceMap | None
    ) -> dict[str, bytes | str] | None:
        if resources is None:
            return self.resources
        if self.resources is None:
            return _normalize_resources(resources)
        merged = dict(self.resources)
        merged.update(resources)
        return merged

    def render(
        self,
        stylesheets: Iterable[CssInput] | None = None,
        *,
        engine: Engine | None = None,
        max_dom_nodes: int | None = None,
        max_pages: int | None = None,
        max_nesting_depth: int | None = None,
        pdf_standard: str | None = None,
        title: str | None = None,
        language: str | None = None,
        author: str | None = None,
        description: str | None = None,
        creation_date: str | None = None,
        attachments: Iterable[Attachment] | None = None,
        resources: ResourceMap | None = None,
        url_fetcher: UrlFetcher | None = None,
    ) -> Document:
        """Lay out and paint the HTML document into an inspectable, sliceable, mergeable ``Document``."""
        extra_css = _normalize_stylesheets(stylesheets)
        att_list = list(attachments) if attachments is not None else None
        eff_resources = self._effective_resources(resources)
        eff_fetcher = url_fetcher if url_fetcher is not None else self.url_fetcher
        if engine is not None:
            doc = engine.render_document(
                self.html,
                base_dir=self.base_dir,
                stylesheets=extra_css,
                max_dom_nodes=max_dom_nodes,
                max_pages=max_pages,
                max_nesting_depth=max_nesting_depth,
                pdf_standard=pdf_standard,
                title=title,
                language=language,
                author=author,
                description=description,
                creation_date=creation_date,
                attachments=att_list,
                resources=eff_resources,
                url_fetcher=eff_fetcher,
            )
            return doc if isinstance(doc, Document) else Document(doc)
        return Document(
            _render_document(
                self.html,
                base_dir=self.base_dir,
                stylesheets=extra_css,
                max_dom_nodes=max_dom_nodes,
                max_pages=max_pages,
                max_nesting_depth=max_nesting_depth,
                pdf_standard=pdf_standard,
                title=title,
                language=language,
                author=author,
                description=description,
                creation_date=creation_date,
                attachments=att_list,
                resources=eff_resources,
                url_fetcher=eff_fetcher,
            )
        )

    @overload
    def write_pdf(
        self,
        target: None = None,
        stylesheets: Iterable[CssInput] | None = None,
        *,
        engine: Engine | None = None,
        max_dom_nodes: int | None = None,
        max_pages: int | None = None,
        max_nesting_depth: int | None = None,
        pdf_standard: str | None = None,
        title: str | None = None,
        language: str | None = None,
        author: str | None = None,
        description: str | None = None,
        creation_date: str | None = None,
        attachments: Iterable[Attachment] | None = None,
        resources: ResourceMap | None = None,
        url_fetcher: UrlFetcher | None = None,
    ) -> bytes: ...

    @overload
    def write_pdf(
        self,
        target: PathLike | IO[bytes],
        stylesheets: Iterable[CssInput] | None = None,
        *,
        engine: Engine | None = None,
        max_dom_nodes: int | None = None,
        max_pages: int | None = None,
        max_nesting_depth: int | None = None,
        pdf_standard: str | None = None,
        title: str | None = None,
        language: str | None = None,
        author: str | None = None,
        description: str | None = None,
        creation_date: str | None = None,
        attachments: Iterable[Attachment] | None = None,
        resources: ResourceMap | None = None,
        url_fetcher: UrlFetcher | None = None,
    ) -> None: ...

    def write_pdf(
        self,
        target: PathLike | IO[bytes] | None = None,
        stylesheets: Iterable[CssInput] | None = None,
        *,
        engine: Engine | None = None,
        max_dom_nodes: int | None = None,
        max_pages: int | None = None,
        max_nesting_depth: int | None = None,
        pdf_standard: str | None = None,
        title: str | None = None,
        language: str | None = None,
        author: str | None = None,
        description: str | None = None,
        creation_date: str | None = None,
        attachments: Iterable[Attachment] | None = None,
        resources: ResourceMap | None = None,
        url_fetcher: UrlFetcher | None = None,
    ) -> bytes | None:
        """Render the HTML document to PDF bytes, a file path, or a binary file-like object."""
        extra_css = _normalize_stylesheets(stylesheets)
        att_list = list(attachments) if attachments is not None else None
        eff_resources = self._effective_resources(resources)
        eff_fetcher = url_fetcher if url_fetcher is not None else self.url_fetcher
        if engine is not None:
            pdf_bytes = engine.render(
                self.html,
                base_dir=self.base_dir,
                stylesheets=extra_css,
                max_dom_nodes=max_dom_nodes,
                max_pages=max_pages,
                max_nesting_depth=max_nesting_depth,
                pdf_standard=pdf_standard,
                title=title,
                language=language,
                author=author,
                description=description,
                creation_date=creation_date,
                attachments=att_list,
                resources=eff_resources,
                url_fetcher=eff_fetcher,
            )
        else:
            pdf_bytes = render(
                self.html,
                base_dir=self.base_dir,
                stylesheets=extra_css,
                max_dom_nodes=max_dom_nodes,
                max_pages=max_pages,
                max_nesting_depth=max_nesting_depth,
                pdf_standard=pdf_standard,
                title=title,
                language=language,
                author=author,
                description=description,
                creation_date=creation_date,
                attachments=att_list,
                resources=eff_resources,
                url_fetcher=eff_fetcher,
            )

        if target is None:
            return pdf_bytes
        if hasattr(target, "write"):
            target.write(pdf_bytes)  # type: ignore[union-attr]
            return None
        Path(target).write_bytes(pdf_bytes)  # type: ignore[arg-type]
        return None

    def render_profiled(
        self,
        stylesheets: Iterable[CssInput] | None = None,
        *,
        engine: Engine | None = None,
        max_dom_nodes: int | None = None,
        max_pages: int | None = None,
        max_nesting_depth: int | None = None,
        pdf_standard: str | None = None,
        title: str | None = None,
        language: str | None = None,
        author: str | None = None,
        description: str | None = None,
        creation_date: str | None = None,
        attachments: Iterable[Attachment] | None = None,
        resources: ResourceMap | None = None,
        url_fetcher: UrlFetcher | None = None,
    ) -> tuple[bytes, RenderProfile]:
        """Render the HTML document and return ``(pdf_bytes, RenderProfile)``."""
        extra_css = _normalize_stylesheets(stylesheets)
        att_list = list(attachments) if attachments is not None else None
        eff_resources = self._effective_resources(resources)
        eff_fetcher = url_fetcher if url_fetcher is not None else self.url_fetcher
        if engine is not None:
            return engine.render_profiled(
                self.html,
                base_dir=self.base_dir,
                stylesheets=extra_css,
                max_dom_nodes=max_dom_nodes,
                max_pages=max_pages,
                max_nesting_depth=max_nesting_depth,
                pdf_standard=pdf_standard,
                title=title,
                language=language,
                author=author,
                description=description,
                creation_date=creation_date,
                attachments=att_list,
                resources=eff_resources,
                url_fetcher=eff_fetcher,
            )
        return render_profiled(
            self.html,
            base_dir=self.base_dir,
            stylesheets=extra_css,
            max_dom_nodes=max_dom_nodes,
            max_pages=max_pages,
            max_nesting_depth=max_nesting_depth,
            pdf_standard=pdf_standard,
            title=title,
            language=language,
            author=author,
            description=description,
            creation_date=creation_date,
            attachments=att_list,
            resources=eff_resources,
            url_fetcher=eff_fetcher,
        )
