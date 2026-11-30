using EditorHelper.Models;

namespace EditorHelper.Services;

/// <summary>
/// Поиск по названию на вкладках со списками: без учёта регистра, «ё» = «е», несколько слов —
/// все должны встретиться в названии (в любом порядке). Работает по уже загруженному
/// каталогу в памяти, поэтому ответ мгновенный и сеть не нужна.
/// </summary>
public static class CatalogSearch
{
    public static List<Resource> Filter(IEnumerable<Resource> resources, string? query)
    {
        var terms = Normalize(query).Split(' ', StringSplitOptions.RemoveEmptyEntries);
        var ordered = Order(resources);
        if (terms.Length == 0) return ordered;
        return ordered.Where(r => Matches(r, terms)).ToList();
    }

    /// <summary>Подходит ли ресурс под запрос (пустой запрос — подходит любой).</summary>
    public static bool Matches(Resource resource, string? query) =>
        Matches(resource, Normalize(query).Split(' ', StringSplitOptions.RemoveEmptyEntries));

    private static bool Matches(Resource resource, string[] terms)
    {
        var title = Normalize(resource.Title);
        return terms.All(title.Contains);
    }

    // Версии одной программы идут подряд, от новой к старой; группа стоит на месте самой свежей
    public static List<Resource> Order(IEnumerable<Resource> resources) =>
        resources
            .Select(r => (Resource: r, Token: CardVersions.VersionToken(r.Title, r.Version)))
            .GroupBy(x => x.Token == null
                ? "id:" + x.Resource.Id
                : $"{x.Resource.Application}|{x.Resource.Type}|{CardVersions.BaseTitle(x.Resource.Title)}")
            .OrderByDescending(g => g.Max(x => x.Resource.PublishedAt))
            .ThenBy(g => g.First().Resource.Title, StringComparer.CurrentCultureIgnoreCase)
            .SelectMany(g => g.Count() == 1
                ? g.Select(x => x.Resource)
                : g.OrderByDescending(x => CardVersions.SortKey(x.Token!)).ThenByDescending(x => x.Resource.PublishedAt).Select(x => x.Resource))
            .ToList();

    internal static string Normalize(string? text) =>
        (text ?? "").Trim().ToLowerInvariant().Replace('ё', 'е');
}
